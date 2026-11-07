use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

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

pub(crate) fn reject_resource_payload(root: &Path) -> MaintenanceResult<()> {
    safe_directory(root)?;
    for entry in fs::read_dir(root).map_err(|_| "maintenance.directory_unreadable")? {
        let entry = entry.map_err(|_| "maintenance.directory_unreadable")?;
        if is_resource_data_name(&entry.file_name().to_string_lossy())
            || entry.file_name().to_string_lossy().eq_ignore_ascii_case(crate::automatic_backup::DIRECTORY) {
            return Err("maintenance.package_contains_user_resources".into());
        }
        if entry.file_name().to_string_lossy().trim_end_matches(['.', ' '])
            .eq_ignore_ascii_case(crate::activation::SHORT_RELEASES_DIRECTORY) {
            return Err("maintenance.package_contains_activation_slots".into());
        }
    }
    Ok(())
}

fn inventory_scoped(root: &Path, data: bool, installed_payload: bool, skip_automatic_backup: bool) -> MaintenanceResult<TreeInventory> {
    safe_directory(root)?;
    let mut files = Vec::new();
    let mut directories = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    let mut seen = BTreeSet::new();
    while let Some(directory) = pending.pop() {
        safe_directory(&directory)?;
        for entry in fs::read_dir(&directory).map_err(|_| "maintenance.directory_unreadable")? {
            let path = entry.map_err(|_| "maintenance.directory_unreadable")?.path();
            let relative = path.strip_prefix(root).map_err(|_| "maintenance.path_escaped_root")?;
            let name = relative.to_str().ok_or("maintenance.path_encoding_not_supported")?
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
            if data && name.eq_ignore_ascii_case(WRITER_LOCK) { continue; }
            if !seen.insert(name.to_lowercase()) {
                return Err("maintenance.case_alias_not_supported".into());
            }
            let information = metadata(&path)?;
            if information.is_dir() {
                directories.push(name);
                pending.push(path);
            } else {
                safe_file(&path)?;
                files.push(TreeFile { path: name, size_bytes: information.len() });
            }
        }
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    directories.sort();
    Ok(TreeInventory { files, directories })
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
    copy_tree_scoped(source, target, data, false)
}

pub(crate) fn copy_payload_tree(source: &Path, target: &Path) -> MaintenanceResult<()> {
    copy_tree_scoped(source, target, false, true)
}

#[cfg(all(test, windows))]
#[derive(Default)]
pub(crate) struct CopyInventoryTrace {
    pub(crate) source: Option<TreeInventory>,
    pub(crate) dat_target: Option<TreeInventory>,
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

fn copy_tree_scoped(source: &Path, target: &Path, data: bool, installed_payload: bool) -> MaintenanceResult<()> {
    let contents = inventory_scoped(source, data, installed_payload, installed_payload)?;
    #[cfg(all(test, windows))]
    COPY_INVENTORY_TRACE.with(|trace| {
        if let Some(trace) = trace.borrow_mut().as_mut() { trace.source = Some(contents.clone()); }
    });
    let bytes = contents.files.iter().try_fold(0u64, |sum, file| sum.checked_add(file.size_bytes));
    if let Some(bytes) = bytes { crate::installer_upgrade::progress::copied(contents.files.len() as u64, bytes, false); }
    safe_directory(target)?;
    if overlaps(source, target)? && !(installed_payload && crate::automatic_backup::is_snapshot_target(source, target)?) {
        return Err("maintenance.copy_roots_overlap".into());
    }
    #[cfg(windows)]
    {
        let robocopy = PathBuf::from(std::env::var_os("SystemRoot")
            .ok_or("maintenance.system_directory_unavailable")?).join("System32/robocopy.exe");
        if !metadata(&robocopy)?.is_file() { return Err("maintenance.copy_tool_unavailable".into()); }
        let source_argument = checked_robocopy_root(source)?;
        let target_argument = checked_robocopy_root(target)?;
        let security = crate::copy_security::CopySecurityPlan::capture(source, target, &contents)?;
        let mut command = std::process::Command::new(robocopy);
        command.args([source_argument.as_os_str(), target_argument.as_os_str()])
            .args(["/E", "/COPY:DAT", "/DCOPY:DAT", "/MT:4", "/R:0", "/W:0", "/XJ", "/NFL", "/NDL", "/NJH", "/NJS", "/NP"]);
        let exclusion = robocopy_path(&source_argument.join(if data { WRITER_LOCK } else { "data" }))?;
        command.arg(if data { "/XF" } else { "/XD" }).arg(&exclusion);
        if !data {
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
        command.creation_flags(0x0800_0000);
        let status = command.status().map_err(|error|
            format!("maintenance.copy_failed:dat_spawn:kind={:?}:os={:?}", error.kind(), error.raw_os_error()))?;
        if !status.code().is_some_and(|code| (0..8).contains(&code)) {
            return Err(format!("maintenance.copy_failed:dat_tool:exit={:?}:source={source_argument:?}:target={target_argument:?}:excluded={exclusion:?}", status.code()));
        }
        let copied = inventory(target, data)?;
        #[cfg(test)]
        COPY_INVENTORY_TRACE.with(|trace| {
            if let Some(trace) = trace.borrow_mut().as_mut() { trace.dat_target = Some(copied.clone()); }
        });
        if serde_json::to_value(&contents).ok() != serde_json::to_value(&copied).ok() {
            return Err("maintenance.copy_inventory_mismatch".into());
        }
        security.apply_and_verify()?;
    }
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
    if let Some(bytes) = bytes { crate::installer_upgrade::progress::copied(contents.files.len() as u64, bytes, true); }
    Ok(())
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

pub(crate) fn executable_files_released(root: &Path) -> MaintenanceResult<()> {
    for entry in inventory_scoped(root, false, false, true)?.files {
        let lower = entry.path.to_ascii_lowercase();
        if !lower.ends_with(".exe") && !lower.ends_with(".dll") { continue; }
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0);
        }
        let _handle = options.open(root.join(entry.path)).map_err(open_error)?;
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
