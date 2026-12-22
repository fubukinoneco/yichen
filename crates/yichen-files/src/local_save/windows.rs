use std::{
    ffi::OsStr,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_file_native::{
    NativeDirectory, NativeError, NativeFile, NativeOverwrite, NativePrivateDirectory,
    ObjectSnapshot, OverwritePhase, OverwriteStep, WindowsFileIdentity, validate_new_name,
};

use super::{LocalSaveOutcome, SystemSaveFileFailure};

const ROOT: &str = "local-save-recovery-v1";
const SLOT_COUNT: u8 = 8;
const MAX_BYTES: u64 = 64 * 1024 * 1024;
const CHUNK_BYTES: u32 = 1024 * 1024;
const MAX_RECORD_BYTES: u32 = 4096;
const SCHEMA: u16 = 1;
type NativeResult<T> = Result<T, NativeError>;
type Hash = [u8; 32];

/// The caller fences the original identity around each bounded native effect.
/// The target commit starts after staging/streaming and never spans a prompt.
pub trait LocalOverwriteGate {
    fn begin_target_commit(&mut self) -> NativeResult<()> { Ok(()) }
    fn end_target_commit(&mut self) {}

    fn run(
        &mut self,
        step: Option<OverwriteStep>,
        effect: &mut dyn FnMut() -> NativeResult<()>,
    ) -> NativeResult<()>;
}

struct TargetCommit<'a, G: LocalOverwriteGate + ?Sized>(&'a mut G);

impl<G: LocalOverwriteGate + ?Sized> Drop for TargetCommit<'_, G> {
    fn drop(&mut self) { self.0.end_target_commit(); }
}

pub(super) struct ExistingTarget {
    parent_path: PathBuf,
    parent: Entity,
    name: String,
    original: ObjectSnapshot,
    digest: Hash,
    consent: Option<OwnerWitness>,
    used: AtomicBool,
}

impl ExistingTarget {
    pub(super) fn bind(parent_path: &Path, name: &str) -> NativeResult<Self> {
        validate_new_name(name)?;
        let parent = NativeDirectory::open_trusted(parent_path)?;
        let mut file = parent.open_local_save_observation(name.as_ref())?;
        let original = file.snapshot()?;
        let digest = hash_file(&mut file, original)?;
        Ok(Self {
            parent_path: parent_path.to_owned(),
            parent: Entity::from_snapshot(parent.snapshot()?)?,
            name: name.to_owned(),
            original,
            digest,
            consent: None,
            used: AtomicBool::new(false),
        })
    }

    pub(super) fn confirm(&mut self, owner: &LocalSaveOwner, accepted: bool) -> bool {
        self.consent = accepted.then(|| owner.witness());
        accepted
    }

    pub(super) fn has_consent(&self) -> bool { self.consent.is_some() }

    fn reopen_parent(&self) -> NativeResult<NativeDirectory> {
        let parent = NativeDirectory::open_trusted(&self.parent_path)?;
        if !self.parent.matches(parent.snapshot()?) {
            return Err(NativeError::VersionConflict);
        }
        Ok(parent)
    }

    fn observed_version_still_present(&self) -> bool {
        self.reopen_parent().and_then(|parent| parent.open_local_save_observation(self.name.as_ref()))
            .and_then(|file| file.snapshot()).is_ok_and(|snapshot| snapshot == self.original)
    }
}

/// Only a native host may bind its original local identity and storage roots.
/// No path or operation authority is accepted from a component or a peer.
pub struct LocalSaveOwner {
    base: PathBuf,
    profile: PathBuf,
    identity_base: PathBuf,
    person: String,
    profile_entity: Entity,
    base_entity: Entity,
    identity_base_entity: Entity,
    key: Hash,
    directory_name: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct OwnerWitness { key: Hash, base: Entity, profile: Entity }

struct OpenRecovery {
    directory: NativePrivateDirectory,
    base: NativeDirectory,
    identity_base: NativeDirectory,
    _profile: NativeDirectory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalSaveReadbackState {
    OriginalBytesPresent,
    SavedBytesPresent,
    VerifiedOriginalCopy,
    Uncertain,
}

/// Private native readback. Keep the location out of IPC, telemetry and logs.
pub struct LocalSaveReadback {
    state: LocalSaveReadbackState,
    verified_backup: Option<PathBuf>,
}

impl LocalSaveReadback {
    #[must_use]
    pub fn state(&self) -> LocalSaveReadbackState { self.state }

    #[must_use]
    pub fn verified_backup(&self) -> Option<&Path> { self.verified_backup.as_deref() }
}

impl LocalSaveOwner {
    pub fn bind(base: &Path, profile: &Path, person: &str) -> NativeResult<Self> {
        crate::validate_identifier(person).map_err(|_| NativeError::InvalidName)?;
        if !base.is_absolute() || profile.file_name() != Some(OsStr::new(person)) {
            return Err(NativeError::AccessDenied);
        }
        let identity_base = profile.parent().filter(|path| path.file_name().and_then(OsStr::to_str)
            .is_some_and(|name| name.eq_ignore_ascii_case("identities")))
            .and_then(Path::parent).ok_or(NativeError::InvalidName)?;
        let base_directory = NativeDirectory::open_trusted(base)?;
        base_directory.require_local_save_volume()?;
        let base_entity = Entity::from_snapshot(base_directory.snapshot()?)?;
        let identity_directory = NativeDirectory::open_trusted(identity_base)?;
        identity_directory.require_local_save_volume()?;
        let identity_base_entity = Entity::from_snapshot(identity_directory.snapshot()?)?;
        let profile_directory = NativeDirectory::open_trusted(profile)?;
        let profile_entity = Entity::from_snapshot(profile_directory.snapshot()?)?;
        if !profile_directory.has_held_ancestor(identity_base_entity.identity())? {
            return Err(NativeError::AccessDenied);
        }
        // Persist the authenticated person partition, not NTFS IDs that a
        // verified cold Data copy necessarily recreates. Live consent below
        // still requires the exact original physical owner's directories.
        let mut digest = Sha256::new();
        digest.update(b"yichen.local-save-recovery-v1\0");
        digest.update(person.as_bytes());
        let key = digest.finalize().into();
        Ok(Self {
            base: base.to_owned(),
            profile: profile.to_owned(),
            identity_base: identity_base.to_owned(),
            person: person.to_owned(),
            profile_entity,
            base_entity,
            identity_base_entity,
            key,
            directory_name: hex(key),
        })
    }

    #[must_use]
    pub fn matches_person(&self, person: &str) -> bool { self.person == person }

    fn witness(&self) -> OwnerWitness {
        OwnerWitness { key: self.key, base: self.base_entity, profile: self.profile_entity }
    }

    fn open(&self, create: bool) -> NativeResult<Option<OpenRecovery>> {
        let base = NativeDirectory::open_trusted(&self.base)?;
        let identity_base = NativeDirectory::open_trusted(&self.identity_base)?;
        let profile = NativeDirectory::open_trusted(&self.profile)?;
        if !self.profile_entity.matches(profile.snapshot()?) || !self.base_entity.matches(base.snapshot()?)
            || !self.identity_base_entity.matches(identity_base.snapshot()?)
            || !profile.has_held_ancestor(self.identity_base_entity.identity())?
        {
            return Err(NativeError::AccessDenied);
        }
        base.require_local_save_volume()?;
        let Some(root) = private_child(&base, ROOT, create)? else { return Ok(None); };
        let directory = match root.open_private_child_directory(self.directory_name.as_ref()) {
            Ok(directory) => directory,
            Err(NativeError::NotFound) if !create => return Ok(None),
            Err(NativeError::NotFound) => match root.create_private_directory(&self.directory_name) {
                Ok(directory) => directory,
                Err(NativeError::Conflict) => root.open_private_child_directory(self.directory_name.as_ref())?,
                Err(error) => return Err(error),
            },
            Err(error) => return Err(error),
        };
        Ok(Some(OpenRecovery { directory, base, identity_base, _profile: profile }))
    }

    fn operation_key(&self, operation: &str) -> NativeResult<Hash> {
        if operation.is_empty() || operation.len() > 1024 {
            return Err(NativeError::InvalidName);
        }
        let mut digest = Sha256::new();
        digest.update(self.key);
        digest.update(operation.as_bytes());
        Ok(digest.finalize().into())
    }

    pub(super) fn observe(&self, target: &ExistingTarget) -> NativeResult<Option<LocalSaveReadback>> {
        let Some(recovery) = self.open(false)? else { return Ok(None); };
        let directory = &recovery.directory;
        let _admission = lease(directory, false)?;
        for index in 0..SLOT_COUNT {
            let slot = Slot::read(directory, index, self.key)?;
            if slot.is_pending_for(target) {
                return Ok(Some(self.readback(directory, &slot, target)));
            }
        }
        Ok(None)
    }

    fn readback(&self, directory: &NativePrivateDirectory, slot: &Slot, target: &ExistingTarget) -> LocalSaveReadback {
        use LocalSaveReadbackState as S;
        let mut result = LocalSaveReadback { state: S::Uncertain, verified_backup: None };
        let Some(intent) = slot.intent.as_ref().map(|record| &record.value) else { return result; };
        let Some(ready) = slot.ready.as_ref().map(|record| &record.value) else {
            if !slot.damaged_record && intent.parent == target.parent && intent.preimage_present(target)
                && target.observed_version_still_present()
            {
                result.state = S::OriginalBytesPresent;
            }
            return result;
        };
        let has_backup = directory.open_local_recovery_file(leaf(slot.index, "backup.bin").as_ref())
            .and_then(|mut file| {
                let snapshot = file.snapshot()?;
                // A verified Data backup copy gets a new NTFS identity. For
                // readback only, qualify the private leaf and the original
                // byte length/digest, never derive cold write authority.
                Ok(snapshot.length == intent.original.length
                    && hash_file(&mut file, snapshot)? == intent.original_sha256)
            }).unwrap_or(false);
        if has_backup {
            result.verified_backup = Some(self.base.join(ROOT).join(&self.directory_name).join(leaf(slot.index, "backup.bin")));
        }
        let current = intent.parent == target.parent && target.observed_version_still_present();
        result.state = if current && intent.preimage_present(target) {
            S::OriginalBytesPresent
        } else if current && intent.target.matches(target.original)
            && comparable_attributes(intent.original.attributes, target.original.attributes)
            && intent.output_bytes == target.original.length && ready.output_sha256 == target.digest {
            S::SavedBytesPresent
        } else if has_backup { S::VerifiedOriginalCopy } else { S::Uncertain };
        result
    }

    pub(super) fn overwrite<E>(
        &self,
        target: &ExistingTarget,
        operation: &str,
        length: u64,
        fill: impl FnOnce(&mut dyn Write) -> Result<(), E>,
        gate: &mut (impl LocalOverwriteGate + ?Sized),
    ) -> Result<LocalSaveOutcome, E> {
        use LocalSaveOutcome as O;
        if target.consent != Some(self.witness()) || target.used.swap(true, Ordering::AcqRel) || length > MAX_BYTES {
            return Ok(O::Failed(SystemSaveFileFailure::TargetInvalid));
        }
        let Some((operation, recovery, _admission)) = self.admit(operation, gate) else {
            return Ok(O::Failed(SystemSaveFileFailure::WriteFailed));
        };
        let directory = &recovery.directory;
        let selected = match self.select_slot(directory, target, operation) {
            Ok(index) => index,
            Err(NativeError::EffectUncertain) => return Ok(O::EffectUncertain),
            Err(_) => return Ok(O::Failed(SystemSaveFileFailure::TargetInvalid)),
        };
        let Ok(intent) = Intent::new(self.key, operation, target, length) else {
            return Ok(O::Failed(SystemSaveFileFailure::TargetInvalid));
        };
        if put_record(directory, &leaf(selected, "intent.json"), &intent).is_err() {
            return Ok(O::Failed(SystemSaveFileFailure::WriteFailed));
        }
        let finish = |state| put_record(directory, &leaf(selected, "terminal.json"), &Terminal {
            intent: intent.clone(), state,
        });
        let stage_name = leaf(selected, "stage.bin");
        let backup_name = leaf(selected, "backup.bin");
        let Ok(mut stage) = Stage::new(directory, &stage_name, length) else {
            let _ = finish(FinalState::NotApplied);
            return Ok(O::Failed(SystemSaveFileFailure::WriteFailed));
        };
        if let Err(error) = fill(&mut stage) {
            let _ = finish(FinalState::NotApplied);
            return Err(error);
        }
        let Ok(output_sha256) = stage.verify() else {
            let _ = finish(FinalState::NotApplied);
            return Ok(O::Failed(SystemSaveFileFailure::WriteFailed));
        };
        let qualified_parent = (|| {
            let parent = target.reopen_parent()?;
            if parent.has_held_ancestor(recovery.identity_base.snapshot()?.identity)?
                || parent.has_held_ancestor(recovery.base.snapshot()?.identity)?
                || target.parent_path.components().any(|component| component.as_os_str().to_str()
                    .is_some_and(|part| part.eq_ignore_ascii_case(ROOT)))
            {
                return Err(NativeError::AccessDenied);
            }
            Ok(parent)
        })();
        let Ok(parent) = qualified_parent else {
            let _ = finish(FinalState::NotApplied);
            return Ok(O::Failed(SystemSaveFileFailure::TargetInvalid));
        };
        if gate.begin_target_commit().is_err() {
            let _ = finish(FinalState::NotApplied);
            return Ok(O::Failed(SystemSaveFileFailure::TargetInvalid));
        }
        // Drop the target handle before allowing the admitted caller's scope
        // to change, even when the commit or live restore fails.
        let commit = TargetCommit(gate);
        let gate = &mut *commit.0;
        let mut overwrite = None;
        if gate.run(None, &mut || {
            overwrite = Some(directory.begin_local_save_overwrite(
                &parent, target.name.as_ref(), target.original, target.digest,
                stage.file()?, output_sha256, &backup_name, MAX_BYTES,
            )?);
            Ok(())
        }).is_err() || overwrite.is_none() {
            let _ = finish(FinalState::NotApplied);
            return Ok(O::Failed(SystemSaveFileFailure::TargetInvalid));
        }
        let mut overwrite = overwrite.expect("checked acquisition");

        let ready = drive(&mut overwrite, &mut stage, gate, true).and_then(|()| {
            let backup = overwrite.info()?.backup.ok_or(NativeError::EffectUncertain)?;
            let ready = Ready {
                operation, output_sha256,
                backup: Entity::from_snapshot(backup)?,
            };
            // Sync and read back the original record before the first target
            // write. A failed publication cannot authorize an effect.
            put_record(directory, &leaf(selected, "ready.json"), &ready)
        });
        if ready.is_err() {
            if finish(FinalState::NotApplied).is_ok() {
                let _ = overwrite.retire_backup();
            }
            return Ok(O::Failed(SystemSaveFileFailure::WriteFailed));
        }

        let applied = drive(&mut overwrite, &mut stage, gate, false);
        if applied.is_err() && !overwrite.info().is_ok_and(|info| info.phase == OverwritePhase::Applied) {
            if restore_if_needed(&mut overwrite).is_err() || finish(FinalState::NotApplied).is_err() {
                return Ok(O::EffectUncertain);
            }
            let _ = overwrite.retire_backup();
            return Ok(O::Failed(SystemSaveFileFailure::WriteFailed));
        }
        if finish(FinalState::Saved).is_err() {
            return Ok(O::EffectUncertain);
        }
        Ok(O::Saved { retained_recovery_copy: overwrite.retire_backup().is_err() })
    }

    fn admit(&self, id: &str, gate: &mut (impl LocalOverwriteGate + ?Sized))
        -> Option<(Hash, OpenRecovery, NativeFile)>
    {
        let operation = self.operation_key(id).ok()?;
        let mut admitted = None;
        gate.run(None, &mut || {
            let recovery = self.open(true)?.ok_or(NativeError::Unavailable)?;
            let admission = lease(&recovery.directory, true)?.ok_or(NativeError::Unavailable)?;
            admitted = Some((operation, recovery, admission));
            Ok(())
        }).ok()?;
        admitted
    }

    fn select_slot(&self, directory: &NativePrivateDirectory, target: &ExistingTarget, operation: Hash)
        -> NativeResult<u8>
    {
        let mut free = None;
        let mut reusable = None;
        for index in 0..SLOT_COUNT {
            let slot = Slot::read(directory, index, self.key)?;
            if slot.is_pending_for(target) {
                return Err(NativeError::EffectUncertain);
            }
            if slot.operation() == Some(operation) {
                // A repeated operation has no write authority, even when a
                // different selected file now has the same visible name.
                return Err(NativeError::Conflict);
            }
            if slot.is_empty() && free.is_none() {
                free = Some(index);
            } else if let Some(record) = slot.terminal.as_ref().filter(|_| !slot.has_work_files && !slot.damaged_record) {
                if reusable.as_ref().is_none_or(|previous: &Slot| {
                    previous.terminal.as_ref().is_some_and(|old| old.value.intent.sequence > record.value.intent.sequence)
                }) {
                    reusable = Some(slot);
                }
            }
        }
        if let Some(index) = free { return Ok(index); }
        let slot = reusable.ok_or(NativeError::LimitExceeded)?;
        slot.retire(directory)?;
        Ok(slot.index)
    }
}

fn private_child(parent: &NativeDirectory, name: &str, create: bool) -> NativeResult<Option<NativePrivateDirectory>> {
    match parent.metadata(name.as_ref()) {
        Ok(child) => parent.open_private_directory(name.as_ref(), child.identity).map(Some),
        Err(NativeError::NotFound) if create => match parent.create_private_directory(name) {
            Ok(directory) => Ok(Some(directory)),
            Err(NativeError::Conflict) => private_child(parent, name, false),
            Err(error) => Err(error),
        },
        Err(NativeError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

fn lease(directory: &NativePrivateDirectory, create: bool) -> NativeResult<Option<NativeFile>> {
    const NAME: &str = "admission";
    let opened = if create { directory.open_staging(NAME.as_ref()) } else {
        directory.open_local_recovery_file(NAME.as_ref())
    };
    let file = match opened {
        Ok(file) => file,
        Err(NativeError::NotFound) if create => match directory.create_staging(NAME) {
            Ok(file) => file,
            Err(NativeError::Conflict) => directory.open_staging(NAME.as_ref())?,
            Err(error) => return Err(error),
        },
        Err(NativeError::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    let current = file.snapshot()?;
    if create {
        directory.qualify_live_owned_staging(NAME.as_ref(), &file, current, 0)?;
    } else if current.length != 0 {
        return Err(NativeError::EffectUncertain);
    }
    Ok(Some(file))
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entity { volume: u64, id: [u8; 16], birth: i64 }

impl Entity {
    fn from_snapshot(snapshot: ObjectSnapshot) -> NativeResult<Self> {
        let (volume, id) = snapshot.identity.id128_parts().ok_or(NativeError::UnsupportedIdentityProfile)?;
        let value = Self { volume, id, birth: snapshot.creation_time };
        if !value.valid() { return Err(NativeError::UnsafeObject); }
        Ok(value)
    }

    fn valid(self) -> bool { self.volume != 0 && self.id != [0; 16] && self.birth > 0 }

    fn matches(self, snapshot: ObjectSnapshot) -> bool {
        snapshot.identity == self.identity() && snapshot.creation_time == self.birth
    }

    fn identity(self) -> WindowsFileIdentity {
        WindowsFileIdentity::WindowsFileId128 { volume: self.volume, file_id: self.id }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    schema: u16,
    owner: Hash,
    operation: Hash,
    sequence: u64,
    parent: Entity,
    target: Entity,
    original: OriginalVersion,
    original_sha256: Hash,
    output_bytes: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginalVersion { length: u64, last_write: i64, change: i64, attributes: u32 }

impl Intent {
    fn new(owner: Hash, operation: Hash, target: &ExistingTarget, output_bytes: u64) -> NativeResult<Self> {
        let old = target.original;
        Ok(Self {
            schema: SCHEMA, owner, operation,
            sequence: u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)
                .map_err(|_| NativeError::Unavailable)?.as_millis()).map_err(|_| NativeError::Unavailable)?,
            parent: target.parent, target: Entity::from_snapshot(old)?,
            original: OriginalVersion { length: old.length, last_write: old.last_write_time,
                change: old.change_time, attributes: old.attributes },
            original_sha256: target.digest, output_bytes,
        })
    }

    fn valid(&self, owner: Hash) -> bool {
        self.schema == SCHEMA && self.owner == owner && self.sequence != 0
            && self.parent.valid() && self.target.valid() && self.parent != self.target
            && self.parent.volume == self.target.volume
            && self.original.length <= MAX_BYTES && self.output_bytes <= MAX_BYTES
    }

    fn preimage_present(&self, target: &ExistingTarget) -> bool {
        self.target.matches(target.original) && self.original.length == target.original.length
            && comparable_attributes(self.original.attributes, target.original.attributes)
            && self.original_sha256 == target.digest
    }
}

fn comparable_attributes(before: u32, now: u32) -> bool {
    const ARCHIVE: u32 = 0x20;
    (before & !ARCHIVE) == (now & !ARCHIVE)
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ready { operation: Hash, output_sha256: Hash, backup: Entity }

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FinalState { Saved, NotApplied }

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Terminal { intent: Intent, state: FinalState }

struct Record<T> { value: T, object: ObjectSnapshot }

struct Slot {
    index: u8,
    intent: Option<Record<Intent>>,
    ready: Option<Record<Ready>>,
    terminal: Option<Record<Terminal>>,
    has_work_files: bool,
    damaged_record: bool,
}

impl Slot {
    fn read(directory: &NativePrivateDirectory, index: u8, owner: Hash) -> NativeResult<Self> {
        let intent: Option<Record<Intent>> = read_record(directory, &leaf(index, "intent.json"))?;
        let (ready, damaged_ready): (Option<Record<Ready>>, _) = read_optional_progress(directory, &leaf(index, "ready.json"))?;
        let (terminal, damaged_terminal): (Option<Record<Terminal>>, _) = read_optional_progress(directory, &leaf(index, "terminal.json"))?;
        let damaged_record = damaged_ready || damaged_terminal;
        let has_work_files = file_present(directory, &leaf(index, "backup.bin"))?
            || file_present(directory, &leaf(index, "stage.bin"))?;
        if intent.as_ref().is_some_and(|record| !record.value.valid(owner))
            || terminal.as_ref().is_some_and(|record| !record.value.intent.valid(owner)
                || intent.as_ref().is_some_and(|intent| intent.value != record.value.intent))
            || ready.as_ref().is_some_and(|record| !record.value.backup.valid()
                || intent.as_ref().is_none_or(|intent| intent.value.operation != record.value.operation))
            || (intent.is_none() && (ready.is_some() || has_work_files))
        {
            return Err(NativeError::EffectUncertain);
        }
        Ok(Self { index, intent, ready, terminal, has_work_files, damaged_record })
    }

    fn operation(&self) -> Option<Hash> {
        self.intent.as_ref().map(|record| record.value.operation)
            .or_else(|| self.terminal.as_ref().map(|record| record.value.intent.operation))
    }

    fn is_pending_for(&self, target: &ExistingTarget) -> bool {
        self.terminal.is_none() && self.intent.as_ref()
            .is_some_and(|record| record.value.target.matches(target.original))
    }

    fn is_empty(&self) -> bool {
        self.intent.is_none() && self.ready.is_none() && self.terminal.is_none()
            && !self.has_work_files && !self.damaged_record
    }

    fn retire(&self, directory: &NativePrivateDirectory) -> NativeResult<()> {
        // The self-contained terminal record is retired last. A process exit
        // between removals cannot turn an old result into a new pending effect.
        let terminal = self.terminal.as_ref().ok_or(NativeError::EffectUncertain)?;
        for (part, snapshot) in [
            ("ready.json", self.ready.as_ref().map(|record| record.object)),
            ("intent.json", self.intent.as_ref().map(|record| record.object)),
            ("terminal.json", Some(terminal.object)),
        ] {
            if let Some(snapshot) = snapshot {
                let mut owned = directory.open_owned_staging(leaf(self.index, part).as_ref(), snapshot.identity,
                    snapshot.creation_time, u64::from(MAX_RECORD_BYTES))?;
                if owned.snapshot()? != snapshot { return Err(NativeError::VersionConflict); }
                owned.remove_owned()?;
            }
        }
        Ok(())
    }
}

fn leaf(slot: u8, part: &str) -> String { format!("slot-{slot:02}-{part}") }

fn file_present(directory: &NativePrivateDirectory, name: &str) -> NativeResult<bool> {
    match directory.open_local_recovery_file(name.as_ref()) {
        Ok(_) => Ok(true),
        Err(NativeError::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

fn read_record<T: for<'a> Deserialize<'a>>(directory: &NativePrivateDirectory, name: &str)
    -> NativeResult<Option<Record<T>>>
{
    let mut file = match directory.open_local_recovery_file(name.as_ref()) {
        Ok(file) => file,
        Err(NativeError::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    let object = file.snapshot()?;
    if object.length == 0 || object.length > u64::from(MAX_RECORD_BYTES) {
        return Err(NativeError::EffectUncertain);
    }
    let bytes = file.read_range(object, 0, object.length as u32)?;
    let value = serde_json::from_slice(&bytes).map_err(|_| NativeError::EffectUncertain)?;
    Ok(Some(Record { value, object }))
}

fn read_optional_progress<T: for<'a> Deserialize<'a>>(directory: &NativePrivateDirectory, name: &str)
    -> NativeResult<(Option<Record<T>>, bool)>
{
    match read_record(directory, name) {
        Ok(record) => Ok((record, false)),
        Err(NativeError::EffectUncertain) => Ok((None, true)),
        Err(error) => Err(error),
    }
}

fn put_record<T: Serialize + for<'a> Deserialize<'a> + PartialEq>(
    directory: &NativePrivateDirectory,
    name: &str,
    value: &T,
) -> NativeResult<()> {
    let bytes = serde_json::to_vec(value).map_err(|_| NativeError::Unavailable)?;
    if bytes.len() > MAX_RECORD_BYTES as usize { return Err(NativeError::LimitExceeded); }
    let mut writer = directory.create_private_staging(name, u64::from(MAX_RECORD_BYTES))?;
    writer.write_all(&bytes).map_err(|_| NativeError::Unavailable)?;
    writer.sync()?;
    let original = writer.snapshot()?;
    drop(writer);
    match read_record::<T>(directory, name)? {
        Some(record) if record.value == *value && record.object.identity == original.identity
            && record.object.creation_time == original.creation_time => Ok(()),
        _ => Err(NativeError::EffectUncertain),
    }
}

fn hash_file(file: &mut NativeFile, snapshot: ObjectSnapshot) -> NativeResult<Hash> {
    if snapshot.length > MAX_BYTES { return Err(NativeError::LimitExceeded); }
    let mut hash = Sha256::new();
    let mut offset = 0;
    while offset < snapshot.length {
        let count = (snapshot.length - offset).min(u64::from(CHUNK_BYTES)) as u32;
        hash.update(file.read_range(snapshot, offset, count)?);
        offset += u64::from(count);
    }
    if file.snapshot()? != snapshot { return Err(NativeError::VersionConflict); }
    Ok(hash.finalize().into())
}

fn hex(digest: Hash) -> String { digest.iter().map(|byte| format!("{byte:02x}")).collect() }

struct Stage<'a> {
    directory: &'a NativePrivateDirectory,
    name: &'a str,
    file: Option<NativeFile>,
    expected: u64,
    written: Option<u64>,
}

impl<'a> Stage<'a> {
    fn new(directory: &'a NativePrivateDirectory, name: &'a str, expected: u64) -> NativeResult<Self> {
        Ok(Self { directory, name, file: Some(directory.create_staging(name)?), expected, written: Some(0) })
    }

    fn file(&mut self) -> NativeResult<&mut NativeFile> {
        self.file.as_mut().ok_or(NativeError::EffectUncertain)
    }

    fn verify(&mut self) -> NativeResult<Hash> {
        let expected = self.expected;
        if self.written != Some(expected) { return Err(NativeError::LimitExceeded); }
        let file = self.file()?;
        file.sync()?;
        let snapshot = file.snapshot()?;
        if snapshot.length != expected { return Err(NativeError::VersionConflict); }
        hash_file(file, snapshot)
    }
}

impl Write for Stage<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let offset = self.written.take().ok_or_else(|| io::Error::other(NativeError::EffectUncertain))?;
        let amount = bytes.len().min(CHUNK_BYTES as usize);
        let next = offset.checked_add(amount as u64).filter(|&next| next <= self.expected)
            .ok_or_else(|| io::Error::other(NativeError::LimitExceeded))?;
        self.file().and_then(|file| file.write_range(offset, &bytes[..amount])).map_err(io::Error::other)?;
        self.written = Some(next);
        Ok(amount)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file().and_then(|file| file.sync()).map_err(io::Error::other)
    }
}

impl Drop for Stage<'_> {
    fn drop(&mut self) {
        if let Some(file) = self.file.take()
            && let Ok(snapshot) = file.snapshot()
            && let Ok(mut owned) = self.directory.consume_live_owned_staging(self.name.as_ref(), file, snapshot, MAX_BYTES)
        {
            // No recovery path replays these candidate bytes. Retire only the
            // held private stage, never the original, even on uncertain exit.
            let _ = owned.remove_owned();
        }
    }
}

fn drive(overwrite: &mut NativeOverwrite, stage: &mut Stage<'_>, gate: &mut (impl LocalOverwriteGate + ?Sized),
    preparing: bool) -> NativeResult<()>
{
    use OverwritePhase as P;
    use OverwriteStep as S;
    loop {
        let step = match (preparing, overwrite.info()?.phase) {
            (true, P::BackupCopy) => S::BackupCopy,
            (true, P::BackupSync) => S::BackupSync,
            (true, P::BackupVerify) => S::BackupVerify,
            (true, P::Ready) | (false, P::Applied) => return Ok(()),
            (false, P::Ready | P::Write) => S::Write,
            (false, P::Eof) => S::Eof,
            (false, P::Sync) => S::Sync,
            (false, P::Verify) => S::Verify,
            _ => return Err(NativeError::Conflict),
        };
        gate.run(Some(step), &mut || overwrite.step(step, Some(stage.file()?)).map(|_| ()))?;
    }
}

fn restore_if_needed(overwrite: &mut NativeOverwrite) -> NativeResult<()> {
    use OverwritePhase as P;
    use OverwriteStep as S;
    if !overwrite.info()?.write_started { return Ok(()); }
    loop {
        let step = match overwrite.info()?.phase {
            P::RestoreCopy => S::RestoreCopy,
            P::RestoreEof => S::RestoreEof,
            P::RestoreSync => S::RestoreSync,
            P::RestoreVerify => S::RestoreVerify,
            P::Restored => return Ok(()),
            _ => S::StartRestore,
        };
        overwrite.step(step, None)?;
    }
}
