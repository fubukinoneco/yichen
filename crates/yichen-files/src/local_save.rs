//! Shared local Save As transaction. The caller must obtain the target from
//! its own authenticated native dialog; this type is not an IPC path DTO.
use std::{fs::{self, File, OpenOptions}, io::{self, Write}, path::{Path, PathBuf}};

use yichen_contracts::{SYSTEM_SAVE_FILE_MAX_BYTES, SystemSaveFileFailure};

pub struct LocalSaveTarget {
    path: PathBuf,
    display_name: String,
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
            || !path.is_absolute() || path.file_name().is_none() {
            return Err(SystemSaveFileFailure::TargetInvalid);
        }
        let mut path = path;
        match path.extension().and_then(|extension| extension.to_str()) {
            Some(extension) if extension.eq_ignore_ascii_case(format) => {},
            Some(_) => return Err(SystemSaveFileFailure::TargetInvalid),
            None => { path.set_extension(format); },
        }
        let target=Self::from_native_file_dialog(path)?;
        if target.display_name.len()>256{return Err(SystemSaveFileFailure::TargetInvalid);}
        Ok(target)
    }

    /// An ordinary file keeps the exact name selected in the native Save As dialog.
    pub fn from_native_file_dialog(path:PathBuf)->Result<Self,SystemSaveFileFailure>{
        if !path.is_absolute()||path.file_name().is_none(){return Err(SystemSaveFileFailure::TargetInvalid);}
        let parent = path.parent().ok_or(SystemSaveFileFailure::TargetInvalid)?;
        if !parent.is_dir() { return Err(SystemSaveFileFailure::TargetInvalid); }
        let display_name = path.file_name().and_then(|name| name.to_str())
            .filter(|name| !name.is_empty() && name.encode_utf16().count() <= 255)
            .ok_or(SystemSaveFileFailure::TargetInvalid)?.to_owned();
        // Reject a current non-file target before accepting its native choice.
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.file_type().is_file() || metadata.file_type().is_symlink() =>
                return Err(SystemSaveFileFailure::TargetInvalid),
            Ok(_) => {},
            Err(error) if error.kind() == io::ErrorKind::NotFound => {},
            Err(_) => return Err(SystemSaveFileFailure::TargetInvalid),
        }
        Ok(Self { path, display_name })
    }

    #[must_use]
    pub fn display_name(&self) -> &str { &self.display_name }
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
    save_with(target, bytes, move_no_replace)
}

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

fn random_suffix() -> io::Result<String> {
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("local save entropy unavailable"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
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
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        let root = workspace.join(".validation").join(format!("shared-local-save-{}", random_suffix().unwrap()));
        fs::create_dir_all(&root).unwrap();
        assert!(root.canonicalize().unwrap().starts_with(workspace.join(".validation")));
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

    #[test]
    fn one_shared_save_contract_covers_create_replace_rollback_and_unknown_without_user_cleanup() {
        let root = fixture();
        let target = target(&root);
        assert_eq!(save_bytes(&target, &[], fixture_move_no_replace), LocalSaveOutcome::Saved { retained_recovery_copy: false });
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

    #[test]
    fn ambiguous_second_rename_never_rolls_back_over_an_already_changed_target() {
        let root = fixture();
        let target = target(&root);
        assert!(matches!(save_bytes(&target, b"original", fixture_move_no_replace), LocalSaveOutcome::Saved { .. }));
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
        assert_eq!(save_with(&new_target, b"own-new", |source, destination| {
            fs::write(destination, b"concurrent-new")?;
            fixture_move_no_replace(source, destination)
        }), LocalSaveOutcome::EffectUncertain);
        assert_eq!(fs::read(&new_target.path).unwrap(), b"concurrent-new");
        assert!(fs::read_dir(&new_root).unwrap().any(|entry| {
            entry.unwrap().path().extension() == Some(std::ffi::OsStr::new("tmp"))
        }));

        let root = fixture();
        let target = target(&root);
        assert!(matches!(save_bytes(&target, b"original", fixture_move_no_replace), LocalSaveOutcome::Saved { .. }));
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
