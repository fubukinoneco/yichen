use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_file_native::{NativeDirectory, NativeError, NativeFile, NativePrivateDirectory, ObjectSnapshot};

use crate::MaintenanceResult;
use crate::managed::archive;
use crate::manifest::{PortableRelease, RELEASE_MANIFEST, ReleaseFile, lower_hex};

use super::{RepairScope, Scope, exists, marker_name, prove_executable_released};

const PLAN: &str = "repair.json";
const DONE: &str = "done";
const INVALID: &str = "maintenance.repair.journal_unproved";
const CHANGED: &str = "maintenance.repair.target_changed";
const MAX_PLAN: u64 = 192 * 1024 * 1024;
const CHUNK: u32 = 1024 * 1024;

#[derive(Clone)]
pub(super) struct Expected {
    size: u64,
    sha: String,
}
pub(super) type Inventory = BTreeMap<String, Expected>;

pub(super) fn expected_files(release: &PortableRelease, manifest_size: u64) -> MaintenanceResult<Inventory> {
    let mut inventory = expected_rows(&release.program_files)?;
    inventory.insert(RELEASE_MANIFEST.into(), Expected {
        size: manifest_size,
        sha: release.manifest_sha256().ok_or(INVALID)?.into(),
    });
    Ok(inventory)
}

pub(super) fn expected_rows(rows: &[ReleaseFile]) -> MaintenanceResult<Inventory> {
    let mut inventory = BTreeMap::new();
    for file in rows {
        if !archive::relative_path(&file.path)
            || file.path.split('/').next().is_some_and(|first|
                first.eq_ignore_ascii_case(crate::automatic_backup::DIRECTORY))
            || inventory.insert(file.path.clone(), Expected { size: file.size_bytes, sha: file.sha256.clone() }).is_some() {
            return Err("maintenance.repair.unsafe_member".into());
        }
    }
    Ok(inventory)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Witness {
    volume: u64,
    id: [u8; 16],
    birth: i64,
    write: i64,
    size: u64,
    attrs: u32,
}

impl Witness {
    fn from(snapshot: ObjectSnapshot) -> MaintenanceResult<Self> {
        let (volume, id) = snapshot.identity.id128_parts().ok_or(INVALID)?;
        if snapshot.creation_time <= 0 { return Err(INVALID.into()); }
        Ok(Self { volume, id, birth: snapshot.creation_time, write: snapshot.last_write_time,
            size: snapshot.length, attrs: snapshot.attributes })
    }

    fn same_entity(&self, snapshot: ObjectSnapshot) -> bool {
        snapshot.identity.id128_parts() == Some((self.volume, self.id)) && snapshot.creation_time == self.birth
    }

    fn same_file(&self, snapshot: ObjectSnapshot) -> bool {
        !snapshot.directory && Self::from(snapshot).as_ref() == Ok(self)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    pub(super) path: String,
    pub(super) original: Option<Witness>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    change: Change,
    staged: Witness,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    schema_version: u32,
    session: String,
    installation: PathBuf,
    resource: PathBuf,
    data: PathBuf,
    selector: Option<String>,
    build: String,
    version: String,
    manifest: String,
    target: Witness,
    work: Witness,
    members: Vec<Member>,
}

pub(super) struct Target {
    root: NativeDirectory,
    path: PathBuf,
    directories: BTreeMap<String, NativeDirectory>,
}

impl Target {
    pub(super) fn open(scope: &Scope) -> MaintenanceResult<Self> {
        Self::open_at(&scope.resource)
    }

    pub(super) fn open_at(path: &Path) -> MaintenanceResult<Self> {
        let root = NativeDirectory::open_trusted(path).map_err(native_error)?;
        Ok(Self { root, path: path.to_path_buf(), directories: BTreeMap::new() })
    }

    fn parent(&mut self, name: &str, create: bool) -> MaintenanceResult<Option<(NativeDirectory, PathBuf)>> {
        let (parent, _) = name.rsplit_once('/').unwrap_or(("", name));
        let mut directory = self.root.clone();
        let mut prefix = String::new();
        let mut path = self.path.clone();
        for part in parent.split('/').filter(|part| !part.is_empty()) {
            if !prefix.is_empty() { prefix.push('/'); }
            prefix.push_str(part);
            path.push(part);
            if let Some(cached) = self.directories.get(&prefix) {
                directory = cached.clone();
            } else {
                let child = if exists(&path)? {
                    crate::tree::safe_directory(&path)?;
                    exact_name(&path)?;
                    directory.open_directory(OsStr::new(part)).map_err(native_error)?
                } else if create {
                    directory.create_directory(part).map_err(native_error)?
                } else { return Ok(None); };
                self.directories.insert(prefix.clone(), child.clone());
                directory = child;
            }
        }
        Ok(Some((directory, path)))
    }

    pub(super) fn scan(&mut self, expected: &Inventory) -> MaintenanceResult<Vec<Change>> {
        let mut changes = Vec::new();
        for (name, file) in expected {
            let original = match self.parent(name, false)? {
                Some((parent, path)) => {
                    let leaf = leaf(name);
                    if let Some(snapshot) = member_at(&parent, &path, leaf)? {
                        let lower = leaf.to_ascii_lowercase();
                        if lower.ends_with(".exe") || lower.ends_with(".dll") {
                            prove_executable_released(&path.join(leaf))?;
                        }
                        if snapshot.length == file.size && verify_member(&parent, leaf, snapshot, file)? { continue; }
                        require_plain_metadata(&parent, leaf, snapshot)?;
                        Some(Witness::from(snapshot)?)
                    } else { None }
                }
                None => None,
            };
            changes.push(Change { path: name.clone(), original });
        }
        Ok(changes)
    }
}

fn leaf(name: &str) -> &str { name.rsplit('/').next().unwrap_or(name) }
fn native_error(error: NativeError) -> String { format!("maintenance.repair.native:{error}") }

fn exact_name(path: &Path) -> MaintenanceResult<()> {
    // An 8.3 alias or a case-only spelling is not an owned manifest name.
    if path.canonicalize().map_err(|_| CHANGED)?.file_name() != path.file_name() {
        return Err("maintenance.repair.member_alias_not_admitted".into());
    }
    Ok(())
}

fn member_at(parent: &NativeDirectory, directory: &Path, name: &str) -> MaintenanceResult<Option<ObjectSnapshot>> {
    let path = directory.join(name);
    match parent.metadata(OsStr::new(name)) {
        Ok(snapshot) => {
            crate::tree::plain_file(&path)?;
            exact_name(&path)?;
            Ok(Some(snapshot))
        }
        Err(NativeError::NotFound) if !exists(&path)? => Ok(None),
        Err(error) => Err(native_error(error)),
    }
}

fn verify_member(parent: &NativeDirectory, name: &str, snapshot: ObjectSnapshot, file: &Expected) -> MaintenanceResult<bool> {
    if snapshot.length != file.size { return Ok(false); }
    let mut input = parent.open_file(OsStr::new(name), false).map_err(native_error)?;
    if input.snapshot().map_err(native_error)? != snapshot { return Err(CHANGED.into()); }
    let mut sha = Sha256::new();
    read_chunks(&mut input, snapshot, |chunk| sha.update(chunk))?;
    Ok(format!("{:x}", sha.finalize()) == file.sha)
}

fn require_plain_metadata(parent: &NativeDirectory, name: &str, snapshot: ObjectSnapshot) -> MaintenanceResult<()> {
    // An owned package filename does not authorize retiring extra streams,
    // extended attributes or special file flags attached to the old entity.
    let error = "maintenance.repair.program_file_metadata_unproved";
    if snapshot.attributes & !(0x20 | 0x80) != 0 { return Err(error.into()); }
    let source = parent.open_move_file_source(OsStr::new(name), snapshot, snapshot.length)
        .map_err(|cause| format!("{error}:{cause}"))?;
    let metadata = source.metadata().map_err(|cause| format!("{error}:{cause}"))?;
    if metadata.streams.len() != 1 || !metadata.extended_attributes.is_empty() { return Err(error.into()); }
    Ok(())
}

fn read_chunks(input: &mut NativeFile, snapshot: ObjectSnapshot, mut read: impl FnMut(&[u8])) -> MaintenanceResult<()> {
    let mut offset = 0;
    while offset < snapshot.length {
        let count = (snapshot.length - offset).min(u64::from(CHUNK)) as u32;
        read(&input.read_range(snapshot, offset, count).map_err(native_error)?);
        offset += u64::from(count);
    }
    Ok(())
}

pub(super) struct Work {
    parent: NativeDirectory,
    directory: NativeDirectory,
    private: NativePrivateDirectory,
    path: PathBuf,
    name: String,
}

impl Work {
    fn open(root: &Path, parent: NativeDirectory, name: String) -> MaintenanceResult<Self> {
        let path = root.join(&name);
        exact_name(&path)?;
        let directory = parent.open_directory(OsStr::new(&name)).map_err(native_error)?;
        let snapshot = directory.snapshot().map_err(native_error)?;
        let private = parent.open_private_directory(OsStr::new(&name), snapshot.identity).map_err(native_error)?;
        Ok(Self { parent, directory, private, path, name })
    }

    pub(super) fn open_pending(scope: &Scope, repair_scope: RepairScope) -> MaintenanceResult<Option<Self>> {
        let root = scope.installation.parent().ok_or(INVALID)?;
        let name = marker_name(&scope.installation, repair_scope);
        if !exists(&root.join(&name))? { return Ok(None); }
        let parent = NativeDirectory::open_trusted(root).map_err(native_error)?;
        Self::open(root, parent, name).map(Some)
    }

    pub(super) fn stage(scope: &Scope, repair_scope: RepairScope, target: &Target, release: &PortableRelease,
        inventory: &Inventory, changes: Vec<Change>, mut write_member: impl FnMut(&str, &mut super::WriteChunk<'_>) -> MaintenanceResult<()>)
        -> MaintenanceResult<(Self, Plan)> {
        let root = scope.installation.parent().ok_or(INVALID)?;
        let parent = NativeDirectory::open_trusted(root).map_err(native_error)?;
        let bytes = changes.iter().try_fold(16 * 1024 * 1024u64, |total, change|
            total.checked_add(inventory[&change.path].size).ok_or("maintenance.repair.size_overflow"))?;
        archive::require_space(root, bytes)?;
        let session = crate::new_session_id();
        let name = format!(".yr-stage-{}", &session[..24]);
        let pending = marker_name(&scope.installation, repair_scope);
        let build = release.build_id.clone().ok_or(INVALID)?;
        let version = release.version.clone();
        let manifest = release.manifest_sha256().ok_or(INVALID)?.to_owned();
        if exists(&root.join(&pending))? { return Err(INVALID.into()); }
        let private = parent.create_private_directory(&name).map_err(native_error)?;
        let work_path = root.join(&name);
        let staged = (|| -> MaintenanceResult<Plan> {
            let directory = parent.open_directory(OsStr::new(&name)).map_err(native_error)?;
            let mut members = Vec::with_capacity(changes.len());
            for (index, change) in changes.into_iter().enumerate() {
                let expected = &inventory[&change.path];
                let name = fresh(index);
                let mut output = private.create_private_staging(&name, expected.size.max(1)).map_err(native_error)?;
                write_member(&change.path, &mut |chunk| output.write_all(chunk)
                    .map_err(|error| format!("maintenance.repair.staging_write_failed:{error}")))?;
                output.sync().map_err(native_error)?;
                drop(output);
                let snapshot = directory.metadata(OsStr::new(&name)).map_err(native_error)?;
                if !verify_member(&directory, &name, snapshot, expected)? {
                    return Err("maintenance.repair.staged_member_integrity_failed".into());
                }
                members.push(Member { change, staged: Witness::from(snapshot)? });
            }
            let plan = Plan { schema_version: 1, session, installation: scope.installation.clone(), resource: scope.resource.clone(),
                data: scope.data.clone(), selector: selector(scope), build, version, manifest,
                target: Witness::from(target.root.snapshot().map_err(native_error)?)?,
                work: Witness::from(private.snapshot().map_err(native_error)?)?, members };
            let bytes = serde_json::to_vec(&plan).map_err(|_| INVALID)?;
            if bytes.len() as u64 > MAX_PLAN { return Err(INVALID.into()); }
            let mut journal = private.create_private_staging(PLAN, MAX_PLAN).map_err(native_error)?;
            journal.write_all(&bytes).map_err(|_| INVALID)?;
            journal.sync().map_err(native_error)?;
            if Scope::open(&scope.installation)? != *scope { return Err(CHANGED.into()); }
            scope.prove_release(release)?;
            if !plan.members.iter().any(|member| member.change.path == RELEASE_MANIFEST)
                && !PortableRelease::read(&scope.resource)?.same_manifest(release) {
                return Err(CHANGED.into());
            }
            Ok(plan)
        })();
        let plan = staged.map_err(|error| format!("{error}; staged_files_retained={}", work_path.display()))?;
        let before = private.snapshot().map_err(native_error)?;
        drop(private);
        // Publish the complete, flushed recovery plan before any live file or
        // directory changes. An interruption before this leaves only staging.
        parent.move_child_write_through(OsStr::new(&name), before, &parent, &pending).map_err(native_error)?;
        Ok((Self::open(root, parent, pending)?, plan))
    }

    pub(super) fn read_plan(&self, scope: &Scope, source: &PortableRelease, target: &Target,
        inventory: &Inventory) -> MaintenanceResult<Plan> {
        self.private.control_security().map_err(native_error)?;
        let mut file = self.directory.open_file(OsStr::new(PLAN), false).map_err(native_error)?;
        let snapshot = file.snapshot().map_err(native_error)?;
        if snapshot.length == 0 || snapshot.length > MAX_PLAN { return Err(INVALID.into()); }
        let mut raw = Vec::with_capacity(snapshot.length as usize);
        read_chunks(&mut file, snapshot, |chunk| raw.extend_from_slice(chunk))?;
        let plan: Plan = serde_json::from_slice(&raw).map_err(|_| INVALID)?;
        if plan.schema_version != 1 || !lower_hex(&plan.session, 64)
            || plan.installation != scope.installation || plan.resource != scope.resource || plan.data != scope.data
            || plan.selector != selector(scope) || source.build_id.as_deref() != Some(&plan.build)
            || source.version != plan.version || source.manifest_sha256() != Some(&plan.manifest)
            || !plan.target.same_entity(target.root.snapshot().map_err(native_error)?)
            || !plan.work.same_entity(self.directory.snapshot().map_err(native_error)?)
            || plan.members.is_empty() || plan.members.len() > inventory.len()
            || !plan.members.windows(2).all(|pair| pair[0].change.path < pair[1].change.path)
            || plan.members.iter().any(|member| inventory.get(&member.change.path)
                .is_none_or(|file| file.size != member.staged.size)
                || member.staged.volume != plan.work.volume
                || member.change.original.as_ref().is_some_and(|old|
                    old.volume != plan.target.volume || old.id == member.staged.id)) {
            return Err(INVALID.into());
        }
        Ok(plan)
    }

    pub(super) fn apply_and_finish(self, plan: &Plan, target: &mut Target, inventory: &Inventory) -> MaintenanceResult<()> {
        if let Err(error) = self.apply(plan, target, inventory, |_| Ok(())) {
            return match self.rollback(plan, target, inventory).and_then(|()| self.finish(plan)) {
                Ok(()) => Err(format!("{error}; maintenance.repair.rolled_back")),
                Err(recovery) => Err(format!("{error}; maintenance.repair.recovery_required:{recovery}")),
            };
        }
        // A zero-byte commit sentinel cannot expose a partial JSON record on
        // termination. Its creation is attempted only after live verification.
        let done = self.private.create_private_staging(DONE, 1).map_err(native_error)?;
        done.sync().map_err(native_error)?;
        drop(done);
        self.finish(plan)
    }

    pub(super) fn apply(&self, plan: &Plan, target: &mut Target, inventory: &Inventory,
        mut after_park: impl FnMut(usize) -> MaintenanceResult<()>) -> MaintenanceResult<()> {
        for (index, member) in plan.members.iter().enumerate() {
            let change = &member.change;
            let name = leaf(&change.path);
            let (parent, path) = target.parent(&change.path, true)?.ok_or(INVALID)?;
            let current = member_at(&parent, &path, name)?;
            let security = match (&change.original, current) {
                (Some(expected), Some(actual)) if expected.same_file(actual) => {
                    require_plain_metadata(&parent, name, actual)?;
                    let security = parent.capture_child_copy_security(OsStr::new(name), false)
                        .map_err(|error| format!("maintenance.repair.security_unproved:{error}"))?;
                    parent.move_child_write_through(OsStr::new(name), actual, &self.directory, &old(index))
                        .map_err(native_error)?;
                    Some(security.dacl_fingerprint())
                }
                (None, None) => None,
                _ => return Err(CHANGED.into()),
            };
            after_park(index)?;
            let staging = self.private.open_staging(OsStr::new(&fresh(index))).map_err(native_error)?;
            let snapshot = staging.snapshot().map_err(native_error)?;
            if !member.staged.same_file(snapshot) { return Err(INVALID.into()); }
            let published = staging.publish_new_file(&parent, name, snapshot).map_err(native_error)?;
            drop(staging);
            if !member.staged.same_file(published.snapshot) { return Err(CHANGED.into()); }
            if let Some(original_dacl) = security {
                let installed = parent.capture_child_copy_security(OsStr::new(name), false)
                    .map_err(|error| format!("maintenance.repair.security_unproved:{error}"))?;
                if installed.dacl_fingerprint() != original_dacl {
                    return Err("maintenance.repair.custom_program_file_acl_requires_preservation".into());
                }
            }
            let final_snapshot = member_at(&parent, &path, name)?.ok_or(CHANGED)?;
            if !member.staged.same_file(final_snapshot)
                || !verify_member(&parent, name, final_snapshot, &inventory[&change.path])? {
                return Err("maintenance.repair.repaired_member_integrity_failed".into());
            }
        }
        Ok(())
    }

    fn rollback(&self, plan: &Plan, target: &mut Target, inventory: &Inventory) -> MaintenanceResult<()> {
        for (index, member) in plan.members.iter().enumerate().rev() {
            let change = &member.change;
            let name = leaf(&change.path);
            let parked = member_at(&self.directory, &self.path, &old(index))?;
            let Some((parent, path)) = target.parent(&change.path, false)? else {
                if change.original.is_none() && parked.is_none() { continue; }
                return Err(CHANGED.into());
            };
            if let Some(current) = member_at(&parent, &path, name)? {
                if change.original.as_ref().is_some_and(|old| old.same_file(current)) && parked.is_none() { continue; }
                if !member.staged.same_file(current)
                    || !verify_member(&parent, name, current, &inventory[&change.path])? {
                    return Err(CHANGED.into());
                }
                if change.original.is_some() && !parked.zip(change.original.as_ref())
                    .is_some_and(|(snapshot, old)| old.same_file(snapshot)) {
                    return Err(INVALID.into());
                }
                parent.move_child_write_through(OsStr::new(name), current, &self.directory, &reverted(index))
                    .map_err(native_error)?;
            }
            match (&change.original, parked) {
                (Some(old_witness), Some(snapshot)) if old_witness.same_file(snapshot) => {
                    self.directory.move_child_write_through(OsStr::new(&old(index)), snapshot, &parent, name)
                        .map_err(native_error)?;
                }
                (None, None) => {}
                _ => return Err(INVALID.into()),
            }
        }
        Ok(())
    }

    pub(super) fn recover(self, plan: &Plan, target: &mut Target, inventory: &Inventory) -> MaintenanceResult<()> {
        if exists(&self.path.join(DONE))? {
            let done = self.directory.open_file(OsStr::new(DONE), false).map_err(native_error)?;
            let snapshot = done.snapshot().map_err(native_error)?;
            if snapshot.length != 0 { return Err(INVALID.into()); }
            for member in &plan.members {
                let change = &member.change;
                let (parent, path) = target.parent(&change.path, false)?.ok_or(CHANGED)?;
                let name = leaf(&change.path);
                let snapshot = member_at(&parent, &path, name)?.ok_or(CHANGED)?;
                if !member.staged.same_file(snapshot)
                    || !verify_member(&parent, name, snapshot, &inventory[&change.path])? {
                    return Err(CHANGED.into());
                }
            }
        } else {
            self.rollback(plan, target, inventory)?;
        }
        self.finish(plan)
    }

    fn finish(self, plan: &Plan) -> MaintenanceResult<()> {
        let root = self.path.parent().ok_or(INVALID)?.to_path_buf();
        let snapshot = self.private.snapshot().map_err(native_error)?;
        if !plan.work.same_entity(snapshot) { return Err(INVALID.into()); }
        let closed = format!(".yr-closed-{}", &plan.session[..24]);
        let Self { parent, directory, private, name, .. } = self;
        drop(directory);
        drop(private);
        // Remove the startup barrier only after commit or rollback is proved.
        // A crash during subsequent cleanup cannot recreate a live transaction.
        parent.move_child_write_through(OsStr::new(&name), snapshot, &parent, &closed).map_err(native_error)?;
        let warning = root.join(&closed);
        if let Err(error) = Self::open(&root, parent, closed).and_then(|work| work.cleanup(plan)) {
            eprintln!("maintenance.repair.closed_cleanup_retained:{error}:{}", warning.display());
        }
        Ok(())
    }

    fn cleanup(self, plan: &Plan) -> MaintenanceResult<()> {
        let snapshot = self.private.snapshot().map_err(native_error)?;
        if !plan.work.same_entity(snapshot) { return Err(INVALID.into()); }
        let remove = |name: &str, witness: Option<&Witness>| -> MaintenanceResult<()> {
            if let Some(actual) = member_at(&self.directory, &self.path, name)? {
                if witness.is_some_and(|expected| !expected.same_file(actual)) { return Err(INVALID.into()); }
                self.directory.remove_owned_child(OsStr::new(name), actual).map_err(native_error)?;
            }
            Ok(())
        };
        for (index, member) in plan.members.iter().enumerate() {
            remove(&fresh(index), Some(&member.staged))?;
            remove(&reverted(index), Some(&member.staged))?;
            if let Some(original) = &member.change.original { remove(&old(index), Some(original))?; }
        }
        // Leave the repair record intact if anything unowned is present.
        for entry in fs::read_dir(&self.path).map_err(|_| INVALID)? {
            if !matches!(entry.map_err(|_| INVALID)?.file_name().to_str(), Some(PLAN | DONE)) {
                return Err(INVALID.into());
            }
        }
        remove(DONE, None)?;
        remove(PLAN, None)?;
        let snapshot = self.private.snapshot().map_err(native_error)?;
        let Self { parent, directory, private, name, .. } = self;
        drop(directory);
        drop(private);
        parent.remove_owned_child(OsStr::new(&name), snapshot).map_err(native_error)
    }
}

fn selector(scope: &Scope) -> Option<String> {
    scope.active.as_ref().map(|(_, bytes)| format!("{:x}", Sha256::digest(bytes)))
}

fn fresh(index: usize) -> String { format!("n-{index}") }
fn old(index: usize) -> String { format!("o-{index}") }
fn reverted(index: usize) -> String { format!("r-{index}") }
