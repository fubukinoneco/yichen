//! Shared local Save As transaction. The caller must obtain the target from
//! its own authenticated native dialog; this type is not an IPC path DTO.
use std::{fs, io, path::{Path, PathBuf}};
#[cfg(not(windows))]
use std::{fs::{File, OpenOptions}, io::Write};

use yichen_contracts::{SYSTEM_SAVE_FILE_MAX_BYTES, SystemSaveFileFailure};
#[cfg(windows)]
use crate::staged_publication::{NewFileStage, NewFileTarget, NewPublicationError, PublishedNewFile};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{LocalOverwriteGate, LocalSaveOwner, LocalSaveReadback, LocalSaveReadbackState};
#[cfg(windows)]
pub use yichen_file_native::{NativeError as LocalOverwriteError, OverwriteStep as LocalOverwriteStep};

pub struct LocalSaveTarget {
    path: PathBuf,
    display_name: String,
    mode: SaveMode,
}

enum SaveMode {
    #[cfg(windows)]
    Existing(windows::ExistingTarget),
    #[cfg(not(windows))]
    Existing,
    #[cfg(windows)]
    Create(NewFileTarget),
    #[cfg(not(windows))]
    Create,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalSaveOutcome {
    Saved { retained_recovery_copy: bool },
    Failed(SystemSaveFileFailure),
    EffectUncertain,
}

impl LocalSaveTarget {
    /// This is a Rust-only native-picker boundary, not authority to write a
    /// path received from a component or remote client.
    pub fn from_native_dialog(path: PathBuf, format: &str) -> Result<Self, SystemSaveFileFailure> {
        if format.is_empty() || format.len() > 24 || !format.bytes().all(|byte| byte.is_ascii_alphanumeric())
            || !path.is_absolute() {
            return Err(SystemSaveFileFailure::TargetInvalid);
        }
        let mut path = path;
        // Match SystemSaveFileRequest, including a name like ".pdf". A name
        // synthesized after the picker closed never grants overwrite authority.
        let name = path.file_name().and_then(|name| name.to_str()).ok_or(SystemSaveFileFailure::TargetInvalid)?;
        let supplemented = match name.rsplit_once('.') {
            Some((_, extension)) if extension.eq_ignore_ascii_case(format) => false,
            Some(_) => return Err(SystemSaveFileFailure::TargetInvalid),
            None => true,
        };
        if supplemented && !path.set_extension(format) { return Err(SystemSaveFileFailure::TargetInvalid); }
        let target = Self::from_dialog(path, !supplemented)?;
        if target.display_name.len() > 256 {
            return Err(SystemSaveFileFailure::TargetInvalid);
        }
        Ok(target)
    }

    /// An ordinary file keeps the exact name selected in the native Save As dialog.
    pub fn from_native_file_dialog(path:PathBuf)->Result<Self,SystemSaveFileFailure>{
        Self::from_dialog(path, true)
    }

    #[cfg(windows)]
    pub(crate) fn create_only(path: PathBuf) -> Result<Self, SystemSaveFileFailure> {
        Self::from_dialog(path, false)
    }

    #[cfg(windows)]
    pub(crate) fn can_register(&self) -> bool {
        match &self.mode {
            SaveMode::Create(_) => true,
            SaveMode::Existing(target) => target.has_consent(),
        }
    }

    fn from_dialog(path: PathBuf, allow_existing: bool) -> Result<Self, SystemSaveFileFailure> {
        if !path.is_absolute()||path.file_name().is_none(){return Err(SystemSaveFileFailure::TargetInvalid);}
        let parent = path.parent().ok_or(SystemSaveFileFailure::TargetInvalid)?;
        if !parent.is_dir() { return Err(SystemSaveFileFailure::TargetInvalid); }
        let display_name = path.file_name().and_then(|name| name.to_str())
            .filter(|name| !name.is_empty() && name.encode_utf16().count() <= 255)
            .ok_or(SystemSaveFileFailure::TargetInvalid)?.to_owned();
        // Reject a current non-file target before accepting its native choice.
        let mode = match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.file_type().is_file() || metadata.file_type().is_symlink() =>
                return Err(SystemSaveFileFailure::TargetInvalid),
            Ok(_) if !allow_existing => return Err(SystemSaveFileFailure::TargetInvalid),
            #[cfg(windows)]
            Ok(_) => SaveMode::Existing(windows::ExistingTarget::bind(parent, &display_name)
                .map_err(|_| SystemSaveFileFailure::TargetInvalid)?),
            #[cfg(not(windows))]
            Ok(_) => SaveMode::Existing,
            Err(error) if error.kind() == io::ErrorKind::NotFound => create_only_target(&path)?,
            Err(_) => return Err(SystemSaveFileFailure::TargetInvalid),
        };
        Ok(Self { path, display_name, mode })
    }

    #[must_use]
    pub fn display_name(&self) -> &str { &self.display_name }

    #[cfg(windows)]
    pub fn requires_overwrite_confirmation(&self) -> bool {
        matches!(self.mode, SaveMode::Existing(_))
    }

    #[cfg(windows)]
    pub(crate) fn new_target(&self) -> Option<&NewFileTarget> {
        match &self.mode {
            SaveMode::Create(target) => Some(target),
            _ => None,
        }
    }

    #[cfg(windows)]
    pub(crate) fn path(&self) -> &Path { &self.path }

    /// Native Save As returns a path, not a proof of overwrite consent for
    /// the exact entity qualified here. A trusted host must ask once more.
    #[cfg(windows)]
    pub fn confirm_overwrite(&mut self, owner: &LocalSaveOwner, confirm: impl FnOnce(&Path) -> bool) -> bool {
        match &mut self.mode {
            SaveMode::Existing(target) => target.confirm(owner, confirm(&self.path)),
            SaveMode::Create(_) => true,
        }
    }

    #[cfg(windows)]
    pub fn observe_prior_overwrite(&self, owner: &LocalSaveOwner) -> Result<Option<LocalSaveReadback>, SystemSaveFileFailure> {
        match &self.mode {
            SaveMode::Existing(target) => owner.observe(target).map_err(|_| SystemSaveFileFailure::WriteFailed),
            SaveMode::Create(_) => Ok(None),
        }
    }

    /// The trusted caller supplies complete new contents, not a path to reopen.
    /// An input failure is returned without writing to the selected original.
    #[cfg(windows)]
    pub fn overwrite_with<E>(
        &self,
        owner: &LocalSaveOwner,
        operation: &str,
        length: u64,
        fill: impl FnOnce(&mut dyn io::Write) -> Result<(), E>,
        gate: &mut (impl LocalOverwriteGate + ?Sized),
    ) -> Result<LocalSaveOutcome, E> {
        match &self.mode {
            SaveMode::Existing(target) => owner.overwrite(target, operation, length, fill, gate),
            SaveMode::Create(_) => Ok(LocalSaveOutcome::Failed(SystemSaveFileFailure::TargetInvalid)),
        }
    }

    #[cfg(windows)]
    pub fn save_new_bytes(&self, bytes: &[u8], gate: &mut dyn LocalOverwriteGate) -> LocalSaveOutcome {
        match &self.mode {
            SaveMode::Create(target) if bytes.len() <= SYSTEM_SAVE_FILE_MAX_BYTES =>
                save_new_windows(target, bytes, |stage| publish_new_with_gate(stage, gate)),
            SaveMode::Create(_) => LocalSaveOutcome::Failed(SystemSaveFileFailure::WriteFailed),
            SaveMode::Existing(_) => LocalSaveOutcome::Failed(SystemSaveFileFailure::TargetInvalid),
        }
    }
}

#[cfg(windows)]
fn create_only_target(path: &Path) -> Result<SaveMode, SystemSaveFileFailure> {
    let target = NewFileTarget::bind(path).map_err(|_| SystemSaveFileFailure::TargetInvalid)?;
    target.require_vacant().map_err(|_| SystemSaveFileFailure::TargetInvalid)?;
    Ok(SaveMode::Create(target))
}

#[cfg(not(windows))]
fn create_only_target(_: &Path) -> Result<SaveMode, SystemSaveFileFailure> {
    Ok(SaveMode::Create)
}

/// Every move must atomically reject an existing destination. Native callers
/// supply their audited no-replace primitive, never a check-then-replace rename.
/// An ambiguous move preserves recovery copies and is not replay permission.
#[must_use]
pub fn save_bytes(
    target: &LocalSaveTarget,
    bytes: &[u8],
    move_no_replace: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> LocalSaveOutcome {
    #[cfg(windows)]
    {
        let _ = move_no_replace;
        match &target.mode {
            SaveMode::Create(target) if bytes.len() <= SYSTEM_SAVE_FILE_MAX_BYTES =>
                save_new_windows(target, bytes, NewFileStage::publish),
            SaveMode::Create(_) => LocalSaveOutcome::Failed(SystemSaveFileFailure::WriteFailed),
            SaveMode::Existing(_) => LocalSaveOutcome::Failed(SystemSaveFileFailure::TargetInvalid),
        }
    }
    #[cfg(not(windows))]
    save_with(target, bytes, move_no_replace)
}

#[cfg(not(windows))]
fn save_with(target: &LocalSaveTarget, bytes: &[u8], mut move_no_replace: impl FnMut(&Path, &Path) -> io::Result<()>) -> LocalSaveOutcome {
    if bytes.len() > SYSTEM_SAVE_FILE_MAX_BYTES {
        return LocalSaveOutcome::Failed(SystemSaveFileFailure::WriteFailed);
    }
    let Some(parent) = target.path.parent() else { return LocalSaveOutcome::Failed(SystemSaveFileFailure::TargetInvalid); };
    let (temporary, mut file) = match create_temporary(parent) {
        Ok(value) => value,
        Err(_) => return LocalSaveOutcome::Failed(SystemSaveFileFailure::WriteFailed),
    };
    if file.write_all(bytes).and_then(|()| file.sync_all()).is_err() {
        drop(file);
        // The only effect so far is our create-new temporary. Do not perform
        // path-based cleanup after any dispatch ambiguity.
        let _ = fs::remove_file(&temporary);
        return LocalSaveOutcome::Failed(SystemSaveFileFailure::WriteFailed);
    }
    drop(file);
    if matches!(target.mode, SaveMode::Create) {
        // A name observed vacant by the picker carries create authority only.
        // Leave any later occupant untouched, including a directory or link.
        return match move_no_replace(&temporary, &target.path) {
            Ok(()) => {
                sync_parent(parent);
                LocalSaveOutcome::Saved { retained_recovery_copy: false }
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&temporary);
                LocalSaveOutcome::Failed(SystemSaveFileFailure::TargetInvalid)
            }
            Err(_) => LocalSaveOutcome::EffectUncertain,
        };
    }
    let metadata = match fs::symlink_metadata(&target.path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(_) => { let _ = fs::remove_file(&temporary); return LocalSaveOutcome::Failed(SystemSaveFileFailure::TargetInvalid); },
    };
    let Some(metadata) = metadata else {
        if move_no_replace(&temporary, &target.path).is_err() { return LocalSaveOutcome::EffectUncertain; }
        sync_parent(parent);
        return LocalSaveOutcome::Saved { retained_recovery_copy: false };
    };
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        let _ = fs::remove_file(&temporary);
        return LocalSaveOutcome::Failed(SystemSaveFileFailure::TargetInvalid);
    }
    let backup = match vacant_name(parent, "bak") {
        Ok(path) => path,
        Err(_) => { let _ = fs::remove_file(&temporary); return LocalSaveOutcome::Failed(SystemSaveFileFailure::WriteFailed); },
    };
    if move_no_replace(&target.path, &backup).is_err() { return LocalSaveOutcome::EffectUncertain; }
    if move_no_replace(&temporary, &target.path).is_err() {
        // Do not let rollback overwrite a target that appeared after a failed
        // dispatch. An error itself is not proof that its rename had no effect.
        if fs::symlink_metadata(&target.path).is_ok()
            || fs::symlink_metadata(&temporary).is_err()
            || move_no_replace(&backup, &target.path).is_err() {
            return LocalSaveOutcome::EffectUncertain;
        }
        sync_parent(parent);
        let _ = fs::remove_file(&temporary);
        return LocalSaveOutcome::Failed(SystemSaveFileFailure::WriteFailed);
    }
    sync_parent(parent);
    let retained_recovery_copy = fs::remove_file(&backup).is_err();
    LocalSaveOutcome::Saved { retained_recovery_copy }
}

#[cfg(windows)]
pub fn publish_new_with_gate(stage: NewFileStage, gate: &mut dyn LocalOverwriteGate)
    -> Result<PublishedNewFile, NewPublicationError>
{
    let mut stage = Some(stage);
    let mut published = None;
    gate.run(None, &mut || {
        published = Some(stage.take().ok_or(LocalOverwriteError::EffectUncertain)?.publish()
            .map_err(|error| match error {
                NewPublicationError::Rejected => LocalOverwriteError::AccessDenied,
                NewPublicationError::EffectUncertain => LocalOverwriteError::EffectUncertain,
            })?);
        Ok(())
    }).map_err(|error| {
        if published.is_some() || error == LocalOverwriteError::EffectUncertain {
            NewPublicationError::EffectUncertain
        } else {
            NewPublicationError::Rejected
        }
    })?;
    published.ok_or(NewPublicationError::Rejected)
}

#[cfg(windows)]
fn save_new_windows(target: &NewFileTarget, bytes: &[u8],
    publish: impl FnOnce(NewFileStage) -> Result<PublishedNewFile, NewPublicationError>) -> LocalSaveOutcome {
    let mut stage = match target.stage(bytes.len() as u64) {
        Ok(stage) => stage,
        Err(NewPublicationError::Rejected) => return LocalSaveOutcome::Failed(SystemSaveFileFailure::WriteFailed),
        Err(NewPublicationError::EffectUncertain) => return LocalSaveOutcome::EffectUncertain,
    };
    for chunk in bytes.chunks(1_048_576) {
        if stage.write_chunk(chunk).is_err() {
            return LocalSaveOutcome::Failed(SystemSaveFileFailure::WriteFailed);
        }
    }
    if stage.sync().is_err() {
        return LocalSaveOutcome::Failed(SystemSaveFileFailure::WriteFailed);
    }
    match publish(stage) {
        Ok(_) => LocalSaveOutcome::Saved { retained_recovery_copy: false },
        Err(NewPublicationError::Rejected) => LocalSaveOutcome::Failed(SystemSaveFileFailure::TargetInvalid),
        Err(NewPublicationError::EffectUncertain) => LocalSaveOutcome::EffectUncertain,
    }
}

#[cfg(any(test, not(windows)))]
fn random_suffix() -> io::Result<String> {
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("local save entropy unavailable"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
#[cfg(not(windows))]
fn create_temporary(parent: &Path) -> io::Result<(PathBuf, File)> {
    for _ in 0..8 {
        let path = parent.join(format!(".yichen-save-{}.tmp", random_suffix()?));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {},
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("local save temporary unavailable"))
}
#[cfg(not(windows))]
fn vacant_name(parent: &Path, extension: &str) -> io::Result<PathBuf> {
    for _ in 0..8 {
        let path = parent.join(format!(".yichen-save-{}.{extension}", random_suffix()?));
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(path),
            Ok(_) => {},
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("local save backup unavailable"))
}
#[cfg(not(windows))]
fn sync_parent(parent: &Path) {
    if let Ok(directory) = File::open(parent) { let _ = directory.sync_all(); }
}

#[cfg(test)]
mod tests {
    use super::*;
    // The shared tests inject a safe owned-fixture move. Real Windows callers
    // use the existing atomic MoveFileExW no-replace primitive instead.
    fn fixture_move_no_replace(source: &Path, target: &Path) -> io::Result<()> {
        fs::hard_link(source, target).map_err(|error| {
            eprintln!("local_save fixture move stage=hard_link kind={:?} raw_os_error={:?} source={:?} target={:?}",
                error.kind(), error.raw_os_error(), source.file_name(), target.file_name());
            error
        })?;
        fs::remove_file(source).map_err(|error| {
            eprintln!("local_save fixture move stage=unlink_source kind={:?} raw_os_error={:?} source={:?} target={:?}",
                error.kind(), error.raw_os_error(), source.file_name(), target.file_name());
            error
        })
    }
    fn fixture() -> PathBuf {
        let scratch = std::env::temp_dir().canonicalize().unwrap();
        let root = scratch.join(format!("shared-local-save-{}", random_suffix().unwrap()));
        fs::create_dir(&root).unwrap();
        assert!(root.canonicalize().unwrap().starts_with(scratch));
        root
    }
    fn target(root: &Path) -> LocalSaveTarget {
        LocalSaveTarget::from_native_dialog(root.join("result.bin"), "bin").unwrap()
    }

    #[test]
    fn native_file_dialog_keeps_user_names_without_changing_formatted_exports() {
        let root = fixture();
        for name in ["README", "renamed.custom", "notes.\u{6587}\u{4ef6}"] {
            let target = LocalSaveTarget::from_native_file_dialog(root.join(name)).unwrap();
            assert_eq!(target.display_name(), name);
            assert_eq!(target.path, root.join(name));
        }
        let export = LocalSaveTarget::from_native_dialog(root.join("README"), "bin").unwrap();
        assert_eq!(export.display_name(), "README.bin");
        assert!(LocalSaveTarget::from_native_dialog(root.join("renamed.custom"), "bin").is_err());
        assert!(LocalSaveTarget::from_native_file_dialog(root.clone()).is_err());
    }

    fn dialog_fixture() -> PathBuf {
        let Some(path) = std::env::var_os("YICHEN_ARTIFACT_OUTPUT") else { return fixture(); };
        let scratch = PathBuf::from(path).canonicalize().unwrap();
        let project = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        assert!(scratch.starts_with(project.join(".tmp/managed-runs")));
        let root = scratch.join(format!("format-dialog-{}", random_suffix().unwrap()));
        fs::create_dir(&root).unwrap();
        root
    }

    #[test]
    fn formatted_dialog_supplement_is_create_only_even_if_another_file_already_exists() {
        let root = dialog_fixture();
        let other = root.join("report.pdf");
        fs::write(&other, b"not chosen").unwrap();
        let supplemented = LocalSaveTarget::from_native_dialog(root.join("report"), "pdf");
        assert!(matches!(supplemented, Err(SystemSaveFileFailure::TargetInvalid)));
        assert_eq!(fs::read(&other).unwrap(), b"not chosen");
        let exact = LocalSaveTarget::from_native_dialog(other, "PDF").unwrap();
        #[cfg(windows)]
        assert!(exact.requires_overwrite_confirmation());
        #[cfg(not(windows))]
        assert!(matches!(exact.mode, SaveMode::Existing));

        let vacant = LocalSaveTarget::from_native_dialog(root.join("empty"), "pdf").unwrap();
        assert_eq!(vacant.display_name(), "empty.pdf");
        assert_eq!(save_bytes(&vacant, b"new", fixture_move_no_replace),
            LocalSaveOutcome::Saved { retained_recovery_copy: false });
        assert_eq!(fs::read(root.join("empty.pdf")).unwrap(), b"new");

        let late = LocalSaveTarget::from_native_dialog(root.join("late"), "pdf").unwrap();
        fs::write(root.join("late.pdf"), b"late occupant").unwrap();
        assert_eq!(save_bytes(&late, b"new", fixture_move_no_replace),
            LocalSaveOutcome::Failed(SystemSaveFileFailure::TargetInvalid));
        assert_eq!(fs::read(root.join("late.pdf")).unwrap(), b"late occupant");
    }

    #[test]
    fn formatted_dialog_preserves_the_exact_dot_name_allowed_by_the_save_request() {
        let root = dialog_fixture();
        fs::write(root.join(".pdf.pdf"), b"not chosen").unwrap();
        let dot = LocalSaveTarget::from_native_dialog(root.join(".pdf"), "pdf").unwrap();
        assert_eq!(dot.display_name(), ".pdf");
        assert_eq!(fs::read(root.join(".pdf.pdf")).unwrap(), b"not chosen");
    }

    #[cfg(windows)]
    #[test]
    fn formatted_dialog_does_not_silently_replace_an_unrepresentable_suffix() {
        use std::os::windows::ffi::OsStringExt;
        let root = dialog_fixture();
        let name: Vec<u16> = "report.".encode_utf16().chain([0xd800]).collect();
        let selected = root.join(std::ffi::OsString::from_wide(&name));
        assert!(matches!(LocalSaveTarget::from_native_dialog(selected, "pdf"),
            Err(SystemSaveFileFailure::TargetInvalid)));
    }

    #[cfg(not(windows))]
    #[test]
    fn one_shared_save_contract_covers_create_replace_rollback_and_unknown_without_user_cleanup() {
        let root = fixture();
        let create = target(&root);
        assert_eq!(save_bytes(&create, &[], fixture_move_no_replace), LocalSaveOutcome::Saved { retained_recovery_copy: false });
        let target = target(&root);
        assert!(fs::read(&target.path).unwrap().is_empty());
        assert_eq!(save_bytes(&target, b"initial", fixture_move_no_replace), LocalSaveOutcome::Saved { retained_recovery_copy: false });
        assert_eq!(save_bytes(&target, &[], fixture_move_no_replace), LocalSaveOutcome::Saved { retained_recovery_copy: false });
        assert!(fs::read(&target.path).unwrap().is_empty());
        assert_eq!(save_bytes(&target, b"replacement", fixture_move_no_replace), LocalSaveOutcome::Saved { retained_recovery_copy: false });
        assert_eq!(fs::read(&target.path).unwrap(), b"replacement");
        let mut calls = 0;
        assert_eq!(save_with(&target, b"not committed", |source, destination| {
            calls += 1;
            if calls == 2 { Err(io::Error::other("synthetic known no effect")) } else { fixture_move_no_replace(source, destination) }
        }), LocalSaveOutcome::Failed(SystemSaveFileFailure::WriteFailed));
        assert_eq!(calls, 3, "one failed publication and one completed rollback");
        assert_eq!(fs::read(&target.path).unwrap(), b"replacement");
        assert!(fs::read_dir(&root).unwrap().all(|entry| {
            let path = entry.unwrap().path();
            !matches!(path.extension().and_then(|value| value.to_str()), Some("bak" | "tmp"))
        }));
        let mut calls = 0;
        assert_eq!(save_with(&target, b"unknown", |source, destination| {
            calls += 1;
            if calls >= 2 { Err(io::Error::other("synthetic rollback failure")) } else { fixture_move_no_replace(source, destination) }
        }), LocalSaveOutcome::EffectUncertain);
        let files: Vec<_> = fs::read_dir(&root).unwrap().map(|entry| entry.unwrap().path()).collect();
        assert!(files.iter().any(|path| path.extension() == Some(std::ffi::OsStr::new("bak"))
            && fs::read(path).unwrap() == b"replacement"));
        assert!(files.iter().any(|path| path.extension() == Some(std::ffi::OsStr::new("tmp"))
            && fs::read(path).unwrap() == b"unknown"));
        eprintln!("owned shared local save fixture retained at {}", root.display());
    }

    #[cfg(not(windows))]
    #[test]
    fn ambiguous_second_rename_never_rolls_back_over_an_already_changed_target() {
        let root = fixture();
        assert!(matches!(save_bytes(&target(&root), b"original", fixture_move_no_replace), LocalSaveOutcome::Saved { .. }));
        let target = target(&root);
        let mut calls = 0;
        assert_eq!(save_with(&target, b"new", |source, destination| {
            calls += 1;
            fixture_move_no_replace(source, destination)?;
            if calls == 2 { Err(io::Error::other("synthetic post-effect lost response")) } else { Ok(()) }
        }), LocalSaveOutcome::EffectUncertain);
        assert_eq!(calls, 2, "no rollback rename or second user effect after unknown");
        assert_eq!(fs::read(&target.path).unwrap(), b"new");
        assert!(fs::read_dir(&root).unwrap().any(|entry| entry.unwrap().path().extension() == Some(std::ffi::OsStr::new("bak"))));
    }

    #[test]
    fn concurrent_new_targets_are_never_replaced_by_publication_or_rollback() {
        let new_root = fixture();
        let new_target = target(&new_root);
        #[cfg(windows)]
        let collision = {
            let SaveMode::Create(selected) = &new_target.mode else { panic!("vacant selection") };
            save_new_windows(selected, b"own-new", |stage| {
                fs::write(&new_target.path, b"concurrent-new").unwrap();
                stage.publish()
            })
        };
        #[cfg(not(windows))]
        let collision = save_with(&new_target, b"own-new", |source, destination| {
            fs::write(destination, b"concurrent-new")?;
            fixture_move_no_replace(source, destination)
        });
        assert_eq!(collision, LocalSaveOutcome::Failed(SystemSaveFileFailure::TargetInvalid));
        assert_eq!(fs::read(&new_target.path).unwrap(), b"concurrent-new");
        assert_eq!(fs::read_dir(&new_root).unwrap().count(), 1);

        #[cfg(not(windows))]
        {
            let root = fixture();
            assert!(matches!(save_bytes(&target(&root), b"original", fixture_move_no_replace), LocalSaveOutcome::Saved { .. }));
            let target = target(&root);
            let mut calls = 0;
            assert_eq!(save_with(&target, b"own-replacement", |source, destination| {
                calls += 1;
                if calls == 2 { return Err(io::Error::other("synthetic publication failure")); }
                if calls == 3 { fs::write(destination, b"concurrent-new")?; }
                fixture_move_no_replace(source, destination)
            }), LocalSaveOutcome::EffectUncertain);
            assert_eq!(calls, 3);
            assert_eq!(fs::read(&target.path).unwrap(), b"concurrent-new");
            let paths: Vec<_> = fs::read_dir(&root).unwrap().map(|entry| entry.unwrap().path()).collect();
            assert!(paths.iter().any(|path| path.extension() == Some(std::ffi::OsStr::new("bak"))
                && fs::read(path).unwrap() == b"original"));
            assert!(paths.iter().any(|path| path.extension() == Some(std::ffi::OsStr::new("tmp"))
                && fs::read(path).unwrap() == b"own-replacement"));
        }
    }

    #[test]
    fn originally_absent_save_as_target_cannot_turn_into_overwrite_authority() {
        let root = fixture();
        let target = target(&root);
        fs::write(&target.path, b"arrived after the picker").unwrap();
        let mut tried_to_move_competitor = false;
        let outcome = save_bytes(&target, b"must not overwrite", |source, destination| {
            if source == target.path {
                tried_to_move_competitor = true;
                return Err(io::Error::other("must not attempt an overwrite"));
            }
            fixture_move_no_replace(source, destination)
        });
        assert!(!tried_to_move_competitor);
        assert_eq!(outcome, LocalSaveOutcome::Failed(SystemSaveFileFailure::TargetInvalid));
        assert_eq!(fs::read(&target.path).unwrap(), b"arrived after the picker");
    }

    #[test]
    fn an_unconfirmed_create_only_save_is_not_replayed() {
        let root = fixture();
        let target = target(&root);
        let mut calls = 0;
        #[cfg(windows)]
        let outcome = {
            let SaveMode::Create(selected) = &target.mode else { panic!("vacant selection") };
            save_new_windows(selected, b"accepted once", |stage| {
                calls += 1;
                stage.publish()?;
                Err(NewPublicationError::EffectUncertain)
            })
        };
        #[cfg(not(windows))]
        let outcome = save_bytes(&target, b"accepted once", |source, destination| {
            calls += 1;
            fixture_move_no_replace(source, destination)?;
            Err(io::Error::other("synthetic post-effect lost response"))
        });
        assert_eq!(outcome, LocalSaveOutcome::EffectUncertain);
        assert_eq!(calls, 1);
        assert_eq!(fs::read(&target.path).unwrap(), b"accepted once");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn create_only_save_keeps_its_qualified_parent_until_publication() {
        let root = fixture();
        let selected = root.join("selected");
        let moved = root.join("renamed");
        fs::create_dir(&selected).unwrap();
        let target = target(&selected);
        assert!(fs::rename(&selected, &moved).is_err());
        assert!(!moved.exists());
        assert_eq!(save_bytes(&target, b"bound parent", |_, _| panic!("unsafe path mover")),
            LocalSaveOutcome::Saved { retained_recovery_copy: false });
        assert_eq!(fs::read(&target.path).unwrap(), b"bound parent");
    }
}
