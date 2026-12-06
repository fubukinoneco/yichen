//! ZIP extraction for separately authenticated complete archives, not installer CPU payloads.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use sha2::{Digest, Sha256};
use zip::{ZipArchive, CompressionMethod};
use crate::{MaintenanceResult, builtin_models, tree};
use crate::installer_upgrade::progress;
use crate::manifest::{MAX_MANIFEST_BYTES, PortableRelease, RELEASE_MANIFEST, ReleaseFile, fast_program};
#[cfg(windows)]
use yichen_file_native::{NativeDirectory, NativeError, NativePrivateControlSecurity, NativePrivateDirectory,
    NativeStagedFileWriter, ObjectSnapshot};

mod python_tar;
pub(crate) use python_tar::extract_python_tar;
#[cfg(all(test, windows))]
mod tests;

pub(crate) fn relative_path(name: &str) -> bool {
    name.len() <= 1024 && !name.chars().any(char::is_control)
        && (crate::manifest::valid_program_path(name) || name == crate::manifest::RELEASE_MANIFEST)
}

pub(crate) fn require_space(root: &Path, bytes: u64) -> MaintenanceResult<()> {
    #[cfg(windows)]
    {
        let directory = yichen_file_native::NativeDirectory::open_trusted(root).map_err(|_| "maintenance.space.unavailable")?;
        if directory.available_to_caller_space().map_err(|_| "maintenance.space.unavailable")?.available_to_caller < bytes {
            return Err("maintenance.space.insufficient".into());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    { let _ = (root, bytes); Err("maintenance.platform_not_supported".into()) }
}

fn empty_destination(destination: &Path) -> MaintenanceResult<()> {
    tree::canonical_root(destination)?;
    if std::fs::read_dir(destination).map_err(|_| "maintenance.archive.destination_invalid")?.next().is_some() {
        return Err("maintenance.archive.destination_not_empty".into());
    }
    Ok(())
}

fn verified_archive(source: &Path, expected_size: Option<u64>, expected_sha256: &str) -> MaintenanceResult<File> {
    #[cfg(windows)]
    crate::install::local_windows_absolute_path(source)
        .map_err(|_| "maintenance.archive.local_source_required")?;
    let mut input = fast_program::open_bound_file(source)?;
    let size = input.metadata().map_err(|_| "maintenance.archive.unreadable")?.len();
    if expected_size.is_some_and(|expected| size != expected) {
        return Err("maintenance.archive.size_mismatch".into());
    }
    progress::work(1, size);
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let count = input.read(&mut buffer).map_err(|_| "maintenance.archive.unreadable")?;
        if count == 0 { break; }
        hash.update(&buffer[..count]);
        progress::advance(0, count as u64);
    }
    if format!("{:x}", hash.finalize()) != expected_sha256 { return Err("maintenance.archive.integrity_failed".into()); }
    progress::advance(1, 0);
    input.seek(SeekFrom::Start(0)).map_err(|_| "maintenance.archive.unreadable")?;
    Ok(input)
}

pub(crate) fn extract_zip(source: &Path, destination: &Path, max_expanded: u64, expected_sha256: &str) -> MaintenanceResult<()> {
    let (archive, entries) = validate_zip(source, destination, max_expanded, expected_sha256)?;
    #[cfg(windows)]
    {
        extract_entries(archive, destination, entries, NativeDirectory::create_staged_file_writer)
    }
    #[cfg(not(windows))]
    { let _ = (archive, entries); Err("maintenance.platform_not_supported".into()) }
}

fn validate_zip(source: &Path, destination: &Path, max_expanded: u64, expected_sha256: &str)
    -> MaintenanceResult<(ZipArchive<File>, BTreeMap<String, u64>)> {
    empty_destination(destination)?;
    progress::range(22, 30);
    progress::stage("verifying_archive");
    let input = verified_archive(source, None, expected_sha256)?;
    progress::range(30, 42);
    progress::stage("extracting_archive");
    progress::activity("counting");
    validate_zip_file(input, max_expanded, false)
}

fn validate_zip_file(input: File, max_expanded: u64, program: bool)
    -> MaintenanceResult<(ZipArchive<File>, BTreeMap<String, u64>)> {
    let mut framing = input.try_clone().map_err(|_| "maintenance.archive.unreadable")?;
    let mut archive = ZipArchive::new(input).map_err(|_| "maintenance.archive.invalid")?;
    if archive.is_empty() || archive.len() > 250_000 || archive.offset() != 0 || !archive.comment().is_empty() {
        return Err("maintenance.archive.invalid".into());
    }
    let mut entries = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut total = 0u64;
    let mut next_header = archive.central_directory_start();
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(|_| "maintenance.archive.invalid")?;
        let name = entry.name().trim_end_matches('/');
        let expected_kind = if entry.is_dir() { 0o040000 } else { 0o100000 };
        if !relative_path(name) || !seen.insert(name.to_lowercase()) || entry.encrypted()
            || (program && name.split('/').next().is_some_and(|part|
                part.eq_ignore_ascii_case(crate::automatic_backup::DIRECTORY)))
            || entry.unix_mode().is_some_and(|mode| mode & 0o170000 != 0 && mode & 0o170000 != expected_kind)
            || !matches!(entry.compression(), CompressionMethod::Stored | CompressionMethod::Deflated)
            || !entry.comment().is_empty() || entry.central_header_start() != next_header {
            return Err("maintenance.archive.entry_not_admitted".into());
        }
        let mut header = [0u8; 46];
        framing.seek(SeekFrom::Start(next_header)).and_then(|_| framing.read_exact(&mut header)).map_err(|_| "maintenance.archive.invalid")?;
        let width = |at| u64::from(u16::from_le_bytes([header[at], header[at+1]]));
        if &header[..4] != b"PK\x01\x02" || width(28) != entry.name_raw().len() as u64 || width(32) != 0 {
            return Err("maintenance.archive.invalid".into());
        }
        next_header = next_header.checked_add(46 + width(28) + width(30) + width(32)).ok_or("maintenance.archive.too_large")?;
        total = total.checked_add(entry.size()).filter(|n| *n <= max_expanded).ok_or("maintenance.archive.too_large")?;
        if !entry.is_dir() { entries.insert(entry.name().to_owned(), entry.size()); }
    }
    Ok((archive, entries))
}

/// In-process evidence: ZIP metadata and manifest come from the same opened,
/// writer-excluding file that matched the caller's authenticated archive hash.
/// A path, preview, or serialized receipt cannot stand in for this object.
pub(crate) struct VerifiedProgramArchive {
    archive: ZipArchive<File>,
    entries: BTreeMap<String, u64>,
    inventory: tree::TreeInventory,
    disk_models: Vec<ReleaseFile>,
    release: PortableRelease,
    manifest_bytes: Vec<u8>,
    expanded_bytes: u64,
    #[cfg(windows)]
    extracted: Option<(PathBuf, ObjectSnapshot, ExtractionLayout)>,
}

#[cfg(windows)]
enum ExtractionLayout {
    Archive,
    Framework,
    FreshInstallation(tree::TreeInventory),
}

impl VerifiedProgramArchive {
    pub(crate) fn open(source: &Path, expected_size: u64, max_expanded: u64, archive_sha256: &str,
        manifest_sha256: &str, dependency_lock_sha256: &str) -> MaintenanceResult<Self> {
        Self::open_with_scope(source, expected_size, max_expanded, archive_sha256, manifest_sha256, dependency_lock_sha256, false)
    }

    pub(crate) fn open_installer(source: &Path, expected_size: u64, max_expanded: u64, archive_sha256: &str,
        manifest_sha256: &str, dependency_lock_sha256: &str) -> MaintenanceResult<Self> {
        Self::open_with_scope(source, expected_size, max_expanded, archive_sha256, manifest_sha256, dependency_lock_sha256, true)
    }

    fn open_with_scope(source: &Path, expected_size: u64, max_expanded: u64, archive_sha256: &str,
        manifest_sha256: &str, dependency_lock_sha256: &str, whole_installer: bool) -> MaintenanceResult<Self> {
        progress::range(22, 30);
        progress::stage("verifying_archive");
        let input = verified_archive(source, Some(expected_size), archive_sha256)?;
        Self::from_authenticated_handle(input, max_expanded, manifest_sha256, dependency_lock_sha256, whole_installer)
    }

    // Only the delta assembler calls this, on its exclusive, delete-on-close
    // handle after authenticating every byte against the signed inventory.
    #[cfg(windows)]
    pub(crate) fn from_delta_handle(mut input: File, max_expanded: u64,
        manifest_sha256: &str, dependency_lock_sha256: &str) -> MaintenanceResult<Self> {
        input.seek(SeekFrom::Start(0)).map_err(|_| "maintenance.archive.unreadable")?;
        Self::from_authenticated_handle(input, max_expanded, manifest_sha256, dependency_lock_sha256, false)
    }

    fn from_authenticated_handle(input: File, max_expanded: u64, manifest_sha256: &str,
        dependency_lock_sha256: &str, whole_installer: bool) -> MaintenanceResult<Self> {
        progress::activity("counting");
        let (mut archive, entries) = validate_zip_file(input, max_expanded, true)?;
        let manifest_bytes = read_member_bytes(&mut archive, &entries, RELEASE_MANIFEST, MAX_MANIFEST_BYTES)?;
        let release = PortableRelease::decode_manifest(&manifest_bytes)?;
        if release.manifest_sha256() != Some(manifest_sha256) {
            return Err("maintenance.archive.manifest_binding_mismatch".into());
        }
        let inventory = program_inventory(&entries)?;
        let disk_models = if release.has_detached_builtin_models() {
            let raw = read_member_bytes(&mut archive, &entries, builtin_models::CATALOG, builtin_models::MAX_CATALOG)?;
            let catalog = builtin_models::bind_catalog(&release, &raw)?;
            if whole_installer {
                if catalog.iter().any(|row| entries.get(&row.path) != Some(&row.size_bytes)) {
                    return Err("maintenance.archive.builtin_model_inventory_mismatch".into());
                }
                fast_program::validate_installer_layout(&release, &inventory, &catalog)?;
                catalog
            } else {
                fast_program::validate_layout(&release, &inventory, false)?;
                Vec::new()
            }
        } else {
            fast_program::validate_layout(&release, &inventory, false)?;
            builtin_models::legacy_files(&release)
        };
        let lock = crate::managed::deps::LOCK_FILE;
        let lock_bytes = read_member_bytes(&mut archive, &entries, lock, 2 * 1024 * 1024)?;
        if format!("{:x}", Sha256::digest(&lock_bytes)) != dependency_lock_sha256
            || release.program_files.iter().find(|member| member.path == lock)
                .is_none_or(|member| member.sha256 != dependency_lock_sha256) {
            return Err("maintenance.archive.dependency_lock_binding_mismatch".into());
        }
        let expanded_bytes = entries.values().sum(); // Bounded by validate_zip_file.
        Ok(Self { archive, entries, inventory, disk_models, release, manifest_bytes, expanded_bytes,
            #[cfg(windows)] extracted: None })
    }

    pub(crate) fn release(&self) -> &PortableRelease { &self.release }
    pub(crate) fn manifest_bytes(&self) -> &[u8] { &self.manifest_bytes }
    pub(crate) fn expanded_size_bytes(&self) -> u64 { self.expanded_bytes }
    pub(crate) fn framework_size_bytes(&self) -> u64 {
        if self.release.has_detached_builtin_models() {
            self.expanded_bytes - self.disk_models.iter().map(|model| model.size_bytes).sum::<u64>()
        } else { self.expanded_bytes }
    }
    #[cfg(windows)]
    pub(crate) fn repairable_model_files(&self) -> &[ReleaseFile] { &self.disk_models }

    #[cfg(windows)]
    fn framework_entries(&self) -> Option<BTreeMap<String, u64>> {
        (self.release.has_detached_builtin_models() && !self.disk_models.is_empty()).then(|| self.entries.iter()
            .filter(|(name, _)| !builtin_models::stock_path(name)).map(|(name, size)| (name.clone(), *size)).collect())
    }

    pub(crate) fn extract_into(&mut self, destination: &Path) -> MaintenanceResult<()> {
        self.extract_into_scoped(destination, false)
    }

    pub(crate) fn extract_framework_into(&mut self, destination: &Path) -> MaintenanceResult<()> {
        self.extract_into_scoped(destination, true)
    }

    fn extract_into_scoped(&mut self, destination: &Path, framework_only: bool) -> MaintenanceResult<()> {
        #[cfg(windows)]
        {
            let native = NativeDirectory::open_trusted(destination)
                .map_err(|error| format!("maintenance.archive.destination_invalid:{error}"))?;
            empty_destination(destination)?;
            let identity = native.snapshot().map_err(|_| "maintenance.archive.destination_invalid")?;
            self.extracted = None;
            let framework = if framework_only { self.framework_entries() } else { None };
            let models = &self.disk_models;
            progress::stage("extracting_archive");
            extract_entries_in(&mut self.archive, &native, framework.as_ref().unwrap_or(&self.entries),
                &BTreeMap::new(),
                NativeDirectory::create_directory, |parent, name, leaf, size| {
                    Ok(ProgramOutput { native: parent.create_staged_file_writer(leaf, size)?,
                        durable: fast_program::durable_member(name), model_hash: model_hash(models, name) })
                })?;
            let layout = if framework.is_some() { ExtractionLayout::Framework } else { ExtractionLayout::Archive };
            self.extracted = Some((destination.to_path_buf(), identity, layout));
            Ok(())
        }
        #[cfg(not(windows))]
        { let _ = (destination, framework_only); Err("maintenance.platform_not_supported".into()) }
    }

    #[cfg(windows)]
    pub(crate) fn extract_into_private(&mut self, destination: &Path, owner: &NativePrivateDirectory)
        -> MaintenanceResult<()> {
        self.extract_private_with_layout(destination, owner, false)
    }

    #[cfg(windows)]
    pub(crate) fn extract_fresh_into_private(&mut self, destination: &Path, owner: &NativePrivateDirectory)
        -> MaintenanceResult<()> {
        self.extract_private_with_layout(destination, owner, self.release.has_detached_builtin_models())
    }

    #[cfg(windows)]
    fn extract_private_with_layout(&mut self, destination: &Path, owner: &NativePrivateDirectory, fresh: bool)
        -> MaintenanceResult<()> {
        self.extracted = None;
        let identity = require_private_destination(destination, owner)?;
        let models = &self.disk_models;
        let (remap, layout) = if fresh {
            let remap = fresh_model_destinations(models)?;
            let mut placed = BTreeMap::new();
            for (name, size) in &self.entries {
                if placed.insert(remap.get(name).unwrap_or(name).clone(), *size).is_some() {
                    return Err("maintenance.archive.builtin_model_inventory_mismatch".into());
                }
            }
            (remap, ExtractionLayout::FreshInstallation(program_inventory(&placed)?))
        } else { (BTreeMap::new(), ExtractionLayout::Archive) };
        progress::stage("extracting_archive");
        extract_entries_in(&mut self.archive, owner, &self.entries, &remap,
            NativePrivateDirectory::create_private_directory,
            |parent, name, leaf, size| {
                Ok(ProgramOutput { native: parent.create_staged_file_writer(leaf, size)?,
                    durable: fast_program::durable_member(name), model_hash: model_hash(models, name) })
            })?;
        self.extracted = Some((destination.to_path_buf(), identity, layout));
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn extract_selected_into_private(&mut self, destination: &Path, owner: &NativePrivateDirectory,
        members: &BTreeSet<String>)
        -> MaintenanceResult<()> {
        let entries = members.iter().map(|name| self.entries.get(name).map(|size| (name.clone(), *size))
            .ok_or("maintenance.archive.entry_not_admitted".into())).collect::<MaintenanceResult<BTreeMap<_, _>>>()?;
        require_private_destination(destination, owner)?;
        progress::stage("extracting_archive");
        extract_entries_in(&mut self.archive, owner, &entries, &BTreeMap::new(), NativePrivateDirectory::create_private_directory,
            |parent, _, leaf, size| parent.create_staged_file_writer(leaf, size))
    }

    #[cfg(windows)]
    pub(crate) fn write_selected_member(&mut self, name: &str, write: impl FnMut(&[u8]) -> MaintenanceResult<()>)
        -> MaintenanceResult<()> {
        let size = *self.entries.get(name).ok_or("maintenance.archive.entry_not_admitted")?;
        stream_member(&mut self.archive, name, size, &mut vec![0u8; size.clamp(1, 1024 * 1024) as usize], write)
    }

    pub(crate) fn verify_extracted(&self, destination: &Path) -> MaintenanceResult<()> {
        #[cfg(windows)]
        {
            let (_, expected, layout) = self.extracted.as_ref().filter(|(path, _, _)| path == destination)
                .ok_or("maintenance.archive.extraction_not_proved")?;
            let owner = NativeDirectory::open_trusted(destination).map_err(|_| "maintenance.archive.destination_invalid")?;
            let actual = owner.snapshot().map_err(|_| "maintenance.archive.destination_invalid")?;
            if expected.identity != actual.identity || expected.creation_time != actual.creation_time {
                return Err("maintenance.archive.extraction_not_proved".into());
            }
            progress::activity("counting");
            if matches!(layout, ExtractionLayout::FreshInstallation(_)) {
                fast_program::reject_fresh_install_data(destination)?;
            } else { fast_program::reject_candidate_data(destination)?; }
            let inventory = tree::program_shape(destination, false)?;
            let framework = if matches!(layout, ExtractionLayout::Framework) {
                self.framework_entries().as_ref().map(program_inventory).transpose()?
            } else { None };
            let expected = match layout {
                ExtractionLayout::FreshInstallation(inventory) => inventory,
                _ => framework.as_ref().unwrap_or(&self.inventory),
            };
            if inventory.directories != expected.directories || !inventory.files.iter()
                .map(|file| (&file.path, file.size_bytes))
                .eq(expected.files.iter().map(|file| (&file.path, file.size_bytes))) {
                return Err("maintenance.program_tree_not_exact".into());
            }
            fast_program::verify_critical_program(&self.release, destination)
        }
        #[cfg(not(windows))]
        { let _ = destination; Err("maintenance.platform_not_supported".into()) }
    }
}

#[cfg(windows)]
fn fresh_model_destinations(models: &[ReleaseFile]) -> MaintenanceResult<BTreeMap<String, String>> {
    if models.is_empty() { return Err("maintenance.archive.builtin_model_inventory_mismatch".into()); }
    models.iter().map(|model| {
        let relative = builtin_models::stable_relative(&model.path).filter(|path| relative_path(path))
            .ok_or("maintenance.archive.builtin_model_inventory_mismatch")?;
        Ok((model.path.clone(), format!("{}/{relative}", builtin_models::ROOT)))
    }).collect()
}

fn read_member_bytes(archive: &mut ZipArchive<File>, entries: &BTreeMap<String, u64>, name: &str, limit: u64)
    -> MaintenanceResult<Vec<u8>> {
    let size = *entries.get(name).filter(|size| **size <= limit).ok_or("maintenance.archive.entry_not_admitted")?;
    let entry = archive.by_name(name).map_err(|_| "maintenance.archive.invalid")?;
    let mut bytes = Vec::with_capacity(size as usize);
    entry.take(size + 1).read_to_end(&mut bytes).map_err(|_| "maintenance.archive.entry_unreadable")?;
    if bytes.len() as u64 != size { return Err("maintenance.archive.size_mismatch".into()); }
    Ok(bytes)
}

fn program_inventory(entries: &BTreeMap<String, u64>) -> MaintenanceResult<tree::TreeInventory> {
    let file_names = entries.keys().map(|name| name.to_lowercase()).collect::<BTreeSet<_>>();
    if file_names.len() != entries.len() { return Err("maintenance.archive.entry_not_admitted".into()); }
    let mut directories = BTreeMap::new();
    for file in entries.keys() {
        let mut current = file.as_str();
        while let Some((parent, _)) = current.rsplit_once('/') {
            let key = parent.to_lowercase();
            if file_names.contains(&key) { return Err("maintenance.archive.entry_not_admitted".into()); }
            if let Some(known) = directories.insert(key, parent) {
                if known != parent { return Err("maintenance.archive.entry_not_admitted".into()); }
            }
            current = parent;
        }
    }
    let mut directories = directories.into_values().map(str::to_owned).collect::<Vec<_>>();
    directories.sort();
    let files = entries.iter().map(|(path, size)| tree::TreeFile { path: path.clone(), size_bytes: *size }).collect();
    Ok(tree::TreeInventory { files, directories })
}

#[cfg(windows)]
fn require_private_destination(destination: &Path, owner: &NativePrivateDirectory) -> MaintenanceResult<ObjectSnapshot> {
    if owner.control_security().map_err(|_| "maintenance.archive.destination_invalid")?
        != NativePrivateControlSecurity::LocalOwnerOnly {
        return Err("maintenance.archive.destination_not_private".into());
    }
    let expected = owner.snapshot().map_err(|_| "maintenance.archive.destination_invalid")?;
    let native = NativeDirectory::open_trusted(destination).map_err(|_| "maintenance.archive.destination_invalid")?;
    if native.snapshot().map_err(|_| "maintenance.archive.destination_invalid")? != expected {
        return Err("maintenance.archive.destination_invalid".into());
    }
    empty_destination(destination)?;
    Ok(expected)
}

#[cfg(windows)]
trait EntryOutput {
    fn write_chunk(&mut self, bytes: &[u8]) -> Result<(), NativeError>;
    fn finish(self) -> Result<(), NativeError>;
}

#[cfg(windows)]
impl EntryOutput for NativeStagedFileWriter {
    fn write_chunk(&mut self, bytes: &[u8]) -> Result<(), NativeError> {
        NativeStagedFileWriter::write_chunk(self, bytes)
    }

    fn finish(self) -> Result<(), NativeError> {
        NativeStagedFileWriter::finish(self)
    }
}

#[cfg(windows)]
struct ProgramOutput<'a> {
    native: NativeStagedFileWriter,
    durable: bool,
    model_hash: Option<(&'a str, Sha256)>,
}

#[cfg(windows)]
fn model_hash<'a>(models: &'a [ReleaseFile], path: &str) -> Option<(&'a str, Sha256)> {
    builtin_models::stock_path(path).then(|| models.iter().find(|model| model.path == path).map(|model| (model.sha256.as_str(), Sha256::new()))).flatten()
}

#[cfg(windows)]
impl EntryOutput for ProgramOutput<'_> {
    fn write_chunk(&mut self, bytes: &[u8]) -> Result<(), NativeError> {
        if let Some((_, digest)) = &mut self.model_hash { digest.update(bytes); }
        self.native.write_chunk(bytes)
    }

    fn finish(self) -> Result<(), NativeError> {
        if self.model_hash.is_some_and(|(expected, digest)| format!("{:x}", digest.finalize()) != expected) {
            return Err(NativeError::VersionConflict);
        }
        if self.durable { self.native.finish() } else { self.native.finish_buffered() }
    }
}

#[cfg(windows)]
fn extract_entries<W: EntryOutput>(
    mut archive: ZipArchive<File>,
    destination: &Path,
    entries: BTreeMap<String, u64>,
    mut create_output: impl FnMut(&NativeDirectory, &str, u64) -> Result<W, NativeError>,
) -> MaintenanceResult<()> {
    let native = NativeDirectory::open_trusted(destination).map_err(|error| format!("maintenance.archive.destination_invalid:{error}"))?;
    extract_entries_in(&mut archive, &native, &entries, &BTreeMap::new(), NativeDirectory::create_directory,
        |parent, _, leaf, size| create_output(parent, leaf, size))
}

#[cfg(windows)]
fn extract_entries_in<D, W: EntryOutput>(archive: &mut ZipArchive<File>, root: &D,
    entries: &BTreeMap<String, u64>,
    destinations: &BTreeMap<String, String>,
    mut create_directory: impl FnMut(&D, &str) -> Result<D, NativeError>,
    mut create_output: impl FnMut(&D, &str, &str, u64) -> Result<W, NativeError>,
) -> MaintenanceResult<()> {
    let mut directories = BTreeMap::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    progress::work(entries.len() as u64, entries.values().sum());
    for (name, &size) in entries {
        let mut parts = destinations.get(name).unwrap_or(name).split('/').collect::<Vec<_>>();
        let leaf = parts.pop().ok_or("maintenance.archive.entry_not_admitted")?;
        let mut parent = String::new();
        for part in parts {
            let next = if parent.is_empty() { part.to_owned() } else { format!("{parent}/{part}") };
            if !directories.contains_key(&next) {
                let parent_dir = if parent.is_empty() { root } else { &directories[&parent] };
                let child = create_directory(parent_dir, part).map_err(|_| "maintenance.archive.destination_conflict")?;
                directories.insert(next.clone(), child);
            }
            parent = next;
        }
        #[cfg(test)]
        let create_started = progress::profile::stamp();
        let parent_dir = if parent.is_empty() { root } else { &directories[&parent] };
        let mut output = create_output(parent_dir, name, leaf, size).map_err(|_| "maintenance.archive.destination_conflict")?;
        #[cfg(test)]
        progress::profile::span("archive_file_create", create_started);
        stream_member(archive, name, size, &mut buffer, |bytes|
            output.write_chunk(bytes).map_err(|_| "maintenance.archive.write_failed".into()))?;
        // Completion includes CRC, size, and checked close. The selected
        // writer determines whether this member also requires durable sync.
        #[cfg(test)]
        let finish_started = progress::profile::stamp();
        output.finish().map_err(|_| "maintenance.archive.write_failed")?;
        #[cfg(test)]
        progress::profile::span("archive_file_finish", finish_started);
        progress::advance(1, 0);
    }
    Ok(())
}

#[cfg(windows)]
fn stream_member(archive: &mut ZipArchive<File>, name: &str, size: u64, buffer: &mut [u8],
    mut write: impl FnMut(&[u8]) -> MaintenanceResult<()>) -> MaintenanceResult<()> {
    let mut incoming = archive.by_name(name).map_err(|_| "maintenance.archive.invalid")?;
    let mut written = 0u64;
    loop {
        let count = incoming.read(buffer).map_err(|_| "maintenance.archive.entry_unreadable")?;
        if count == 0 { break; } // ZIP checks CRC at EOF, including zero-byte members.
        written = written.checked_add(count as u64).filter(|n| *n <= size).ok_or("maintenance.archive.size_mismatch")?;
        write(&buffer[..count])?;
        progress::advance(0, count as u64);
    }
    if written != size { return Err("maintenance.archive.size_mismatch".into()); }
    Ok(())
}
