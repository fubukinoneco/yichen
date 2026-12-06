use std::{fs, io::Read, path::Path};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::activation::{self, ACTIVE_RELEASE_FILE, ActiveRelease, ROOT_SCRIPTS};
use crate::manifest::{self, PortableRelease, ReleaseFile, lower_hex, sha256_file};
use crate::{MaintenanceResult, tree};

pub(crate) const SAVE: &str = "old-root";
const LAUNCHER: &str = "yichen.exe";
const STAGE: &str = ".h";
const UNSAFE: &str = "maintenance.legacy_root_handoff_unproved";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RootHandoff {
    descriptor_sha256: Option<String>,
    launcher_dacl: [u8; 32],
}

pub(super) fn admit_layout(installation: &Path, previous: Option<&ActiveRelease>) -> MaintenanceResult<PortableRelease> {
    let base = PortableRelease::read(installation)?;
    let a09 = manifest::short_reviewed::SOURCE_BUILD;
    let a08 = manifest::a08_reviewed_20261104::SOURCE_BUILD;
    let managed = previous.is_some_and(|value| value.active_build_id.is_some());
    let valid = match previous {
        Some(value) if managed => value.schema_version == 1 && value.base_build_id == manifest::A07_BUILD_ID
            && value.active_build_id.as_deref() == Some(a09)
            && value.previous_build_id.as_deref().is_none_or(|id| id == a08),
        Some(value) => value.schema_version == 1 && value.base_build_id == a09 && value.previous_build_id.is_none(),
        None => true,
    };
    if !valid || !manifest::short_reviewed::legacy_base(&base)
        || base.build_id.as_deref() != Some(if managed { manifest::A07_BUILD_ID } else { a09 })
    {
        return Err(UNSAFE.into());
    }
    let long = installation.join(activation::RELEASES_DIRECTORY);
    if present(&long)? {
        if tree::canonical_root(&long)? != long { return Err(UNSAFE.into()); }
        for entry in fs::read_dir(&long).map_err(|_| UNSAFE)? {
            let entry = entry.map_err(|_| UNSAFE)?;
            let name = entry.file_name();
            tree::safe_directory(&entry.path())?;
            if managed && name == a09 { continue; }
            if previous.and_then(|value| value.previous_build_id.as_deref()) == Some(a08) && name == a08
                && manifest::short_reviewed::previous_long_slot(&PortableRelease::read(&entry.path())?)
            {
                continue;
            }
            return Err(UNSAFE.into());
        }
    }
    for name in ROOT_SCRIPTS {
        if present(&installation.join(name))? { return Err(UNSAFE.into()); }
    }
    Ok(base)
}

fn present(path: &Path) -> MaintenanceResult<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(UNSAFE.into()),
    }
}

fn member<'a>(release: &'a PortableRelease, name: &str) -> MaintenanceResult<&'a ReleaseFile> {
    release.program_files.iter().find(|file| file.path == name).ok_or_else(|| UNSAFE.into())
}

fn matches_member(path: &Path, file: &ReleaseFile) -> MaintenanceResult<bool> {
    tree::safe_file(path)?;
    Ok(fs::metadata(path).map_err(|_| UNSAFE)?.len() == file.size_bytes && sha256_file(path)? == file.sha256)
}

fn digest(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

impl RootHandoff {
    pub(super) fn validate(&self, previous: &ActiveRelease, session_id: &str) -> MaintenanceResult<()> {
        if previous.schema_version != 1 || previous.base_build_id != manifest::A07_BUILD_ID
            && previous.base_build_id != manifest::short_reviewed::SOURCE_BUILD
            || self.descriptor_sha256.as_ref().is_some_and(|sha| !lower_hex(sha, 64))
            || self.descriptor_sha256.is_none() && (previous.active_build_id.is_some() || previous.session_id != session_id)
        {
            return Err(UNSAFE.into());
        }
        Ok(())
    }

    pub(crate) fn previously_absent(&self) -> bool { self.descriptor_sha256.is_none() }

    pub(super) fn original_descriptor(&self, session: &Path, previous: &ActiveRelease) -> MaintenanceResult<Option<Vec<u8>>> {
        let path = session.join(SAVE).join(ACTIVE_RELEASE_FILE);
        let Some(expected) = &self.descriptor_sha256 else {
            return if present(&path)? { Err(UNSAFE.into()) } else { Ok(None) };
        };
        tree::canonical_root(&session.join(SAVE))?;
        tree::safe_file(&path)?;
        let mut bytes = Vec::new();
        fs::File::open(path).map_err(|_| UNSAFE)?.take(activation::DESCRIPTOR_LIMIT + 1)
            .read_to_end(&mut bytes).map_err(|_| UNSAFE)?;
        if digest(&bytes) != *expected || activation::decode_descriptor(&bytes)? != *previous {
            return Err(UNSAFE.into());
        }
        Ok(Some(bytes))
    }
}

#[cfg(windows)]
pub(super) use windows::{stage, publish, restore, verify};

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{ffi::OsStr, io::Write, path::PathBuf};
    use yichen_file_native::{NativeDirectory, NativePrivateDirectory};
    use yichen_webview_native::durable_move;

    fn private(parent: &Path, name: &str) -> MaintenanceResult<(PathBuf, NativePrivateDirectory)> {
        let directory = NativeDirectory::open_trusted(parent).map_err(|_| UNSAFE)?
            .create_private_directory(name).map_err(|_| UNSAFE)?;
        Ok((parent.join(name), directory))
    }

    fn publication_names(candidate: &PortableRelease) -> impl Iterator<Item = &'static str> + '_ {
        std::iter::once(LAUNCHER).chain(ROOT_SCRIPTS.into_iter().filter(move |name|
            candidate.program_files.iter().any(|file| file.path == *name)))
    }

    fn dacl(path: &Path) -> MaintenanceResult<[u8; 32]> {
        let directory = NativeDirectory::open_trusted(path.parent().ok_or(UNSAFE)?).map_err(|_| UNSAFE)?;
        Ok(directory.capture_child_copy_security(path.file_name().ok_or(UNSAFE)?, false)
            .map_err(|_| UNSAFE)?.dacl_fingerprint())
    }

    fn copy(source: &Path, target: &Path, owner: &NativePrivateDirectory, file: &ReleaseFile,
        fingerprint: [u8; 32]) -> MaintenanceResult<()> {
        tree::safe_file(source)?;
        let mut input = fs::File::open(source).map_err(|_| UNSAFE)?.take(file.size_bytes.saturating_add(1));
        let name = target.file_name().and_then(OsStr::to_str).ok_or(UNSAFE)?;
        let mut output = owner.create_private_staging(name, file.size_bytes.max(1)).map_err(|_| UNSAFE)?;
        if std::io::copy(&mut input, &mut output).map_err(|_| UNSAFE)? != file.size_bytes { return Err(UNSAFE.into()); }
        output.sync().map_err(|_| UNSAFE)?;
        drop(output);
        if !matches_member(target, file)? || dacl(target)? != fingerprint { return Err(UNSAFE.into()); }
        Ok(())
    }

    pub(in crate::transaction) fn stage(installation: &Path, slot: &Path, session: &Path,
        base: &PortableRelease, candidate: &PortableRelease, descriptor: Option<&[u8]>) -> MaintenanceResult<RootHandoff> {
        let old = member(base, LAUNCHER)?;
        let fingerprint = dacl(&installation.join(LAUNCHER))?;
        let (saved, backup) = private(session, SAVE)?;
        copy(&installation.join(LAUNCHER), &saved.join(LAUNCHER), &backup, old, fingerprint)?;
        if let Some(bytes) = descriptor {
            let mut output = backup.create_private_staging(ACTIVE_RELEASE_FILE, activation::DESCRIPTOR_LIMIT).map_err(|_| UNSAFE)?;
            output.write_all(bytes).map_err(|_| UNSAFE)?;
            output.sync().map_err(|_| UNSAFE)?;
        }
        drop(backup);
        crate::automatic_backup::record_copy(&saved, &tree::inventory(&saved, false)?)?;
        let (scratch, owner) = private(slot, STAGE)?;
        for name in publication_names(candidate) {
            copy(&slot.join(name), &scratch.join(name), &owner, member(candidate, name)?, fingerprint)?;
        }
        Ok(RootHandoff { descriptor_sha256: descriptor.map(digest), launcher_dacl: fingerprint })
    }

    #[derive(PartialEq, Eq)]
    struct RootState { launcher_replaced: bool, scripts: [bool; ROOT_SCRIPTS.len()] }

    fn classify(installation: &Path, base: &PortableRelease, candidate: &PortableRelease,
        proof: &RootHandoff) -> MaintenanceResult<RootState> {
        let launcher = installation.join(LAUNCHER);
        let replaced = if matches_member(&launcher, member(base, LAUNCHER)?)? { false }
            else if matches_member(&launcher, member(candidate, LAUNCHER)?)? { true }
            else { return Err(UNSAFE.into()); };
        if dacl(&launcher)? != proof.launcher_dacl { return Err(UNSAFE.into()); }
        let mut scripts = [false; ROOT_SCRIPTS.len()];
        for (index, name) in ROOT_SCRIPTS.into_iter().enumerate() {
            let path = installation.join(name);
            if present(&path)? {
                if !matches_member(&path, member(candidate, name)?)? || dacl(&path)? != proof.launcher_dacl {
                    return Err(UNSAFE.into());
                }
                scripts[index] = true;
            }
        }
        Ok(RootState { launcher_replaced: replaced, scripts })
    }

    pub(in crate::transaction) fn verify(installation: &Path, base: &PortableRelease, candidate: &PortableRelease,
        proof: &RootHandoff, replaced: bool) -> MaintenanceResult<()> {
        let scripts = ROOT_SCRIPTS.map(|name| replaced && publication_names(candidate).any(|entry| entry == name));
        if classify(installation, base, candidate, proof)? != (RootState { launcher_replaced: replaced, scripts }) {
            return Err(UNSAFE.into());
        }
        Ok(())
    }

    pub(in crate::transaction) fn publish(installation: &Path, slot: &Path, base: &PortableRelease,
        candidate: &PortableRelease, proof: &RootHandoff) -> MaintenanceResult<()> {
        verify(installation, base, candidate, proof, false)?;
        let stage = slot.join(STAGE);
        if tree::canonical_root(&stage)? != stage { return Err(UNSAFE.into()); }
        let parent = NativeDirectory::open_trusted(slot).map_err(|_| UNSAFE)?;
        let original = parent.metadata(OsStr::new(STAGE)).map_err(|_| UNSAFE)?;
        for name in publication_names(candidate) {
            let source = stage.join(name);
            if !matches_member(&source, member(candidate, name)?)? || dacl(&source)? != proof.launcher_dacl {
                return Err(UNSAFE.into());
            }
            durable_move(&source, &installation.join(name), name == LAUNCHER).map_err(|_| UNSAFE)?;
            #[cfg(test)]
            if super::FAIL_AFTER_LAUNCHER.with(|flag| flag.replace(false)) {
                return Err("maintenance.synthetic_root_handoff_failure".into());
            }
        }
        let current = parent.metadata(OsStr::new(STAGE)).map_err(|_| UNSAFE)?;
        if current.identity != original.identity || current.creation_time != original.creation_time {
            return Err(UNSAFE.into());
        }
        parent.remove_owned_child(OsStr::new(STAGE), current).map_err(|_| UNSAFE)?;
        verify(installation, base, candidate, proof, true)
    }

    pub(in crate::transaction) fn restore(installation: &Path, slot: &Path, session: &Path, base: &PortableRelease,
        candidate: &PortableRelease, proof: &RootHandoff, restore_pointer: impl FnOnce() -> MaintenanceResult<()>) -> MaintenanceResult<()> {
        let state = classify(installation, base, candidate, proof)?;
        let saved = session.join(SAVE);
        if tree::canonical_root(&saved)? != saved { return Err(UNSAFE.into()); }
        let saved = saved.join(LAUNCHER);
        let old = member(base, LAUNCHER)?;
        if !matches_member(&saved, old)? || dacl(&saved)? != proof.launcher_dacl { return Err(UNSAFE.into()); }
        // Prepare the old executable before touching the selector; a failed
        // copy remains in the failed slot and never changes the live root.
        let restore = if state.launcher_replaced {
            let nonce = crate::new_session_id();
            let (directory, owner) = private(slot, &format!(".h-{}", &nonce[..16]))?;
            let path = directory.join(LAUNCHER);
            copy(&saved, &path, &owner, old, proof.launcher_dacl)?;
            Some(path)
        } else { None };
        restore_pointer()?;
        if let Some(path) = restore {
            durable_move(&path, &installation.join(LAUNCHER), true).map_err(|_| UNSAFE)?;
        }
        let parent = NativeDirectory::open_trusted(installation).map_err(|_| UNSAFE)?;
        for (name, published) in ROOT_SCRIPTS.into_iter().zip(state.scripts) {
            if published {
                let snapshot = parent.metadata(OsStr::new(name)).map_err(|_| UNSAFE)?;
                let path = installation.join(name);
                if !matches_member(&path, member(candidate, name)?)? || dacl(&path)? != proof.launcher_dacl {
                    return Err(UNSAFE.into());
                }
                parent.remove_owned_child(OsStr::new(name), snapshot).map_err(|_| UNSAFE)?;
            }
        }
        verify(installation, base, candidate, proof, false)
    }
}

#[cfg(all(test, windows))]
thread_local! {
    pub(super) static FAIL_AFTER_LAUNCHER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
