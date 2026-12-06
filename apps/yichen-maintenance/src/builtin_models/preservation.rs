use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::MaintenanceResult;
use crate::manifest::PortableRelease;

use super::stable_relative;

const INVALID: &str = "maintenance.builtin_models.move_plan_invalid";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entity {
    volume: u64,
    file_id: [u8; 16],
    created: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveFile {
    legacy_path: String,
    file: Entity,
    legacy_parent: Entity,
    stable_parent: Entity,
}

/// A write-ahead plan: a file is either at its old name or at its permanent
/// name. Recovery never infers ownership from bytes, name or permissions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelMove {
    schema_version: u32,
    files: Vec<MoveFile>,
}

impl ModelMove {
    pub(crate) fn validate(&self, volume: u64) -> MaintenanceResult<()> {
        let mut stable_paths = BTreeSet::new();
        let mut file_ids = BTreeSet::new();
        if self.schema_version != 1 || self.files.len() > super::paths().len()
            || self.files.windows(2).any(|pair| pair[0].legacy_path >= pair[1].legacy_path)
            || self.files.iter().any(|entry| {
                !stable_relative(&entry.legacy_path).is_some_and(|path| stable_paths.insert(path))
                    || !file_ids.insert(entry.file.file_id)
                    || [&entry.file, &entry.legacy_parent, &entry.stable_parent].into_iter()
                        .any(|stamp| volume == 0 || stamp.volume != volume || stamp.file_id == [0; 16] || stamp.created <= 0)
                    || entry.legacy_parent == entry.stable_parent
            }) {
            return Err(INVALID.into());
        }
        Ok(())
    }

    fn legacy_paths(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|entry| entry.legacy_path.as_str())
    }

    #[cfg(windows)]
    pub(crate) fn legacy_objects(&self) -> impl Iterator<Item = (&str, u64, [u8; 16], i64)> {
        self.files.iter().map(|entry| (entry.legacy_path.as_str(), entry.file.volume, entry.file.file_id, entry.file.created))
    }

    pub(crate) fn validate_pair(&self, previous: &PortableRelease, target: &PortableRelease) -> MaintenanceResult<()> {
        let known = previous.program_files.iter().map(|row| row.path.as_str()).collect::<BTreeSet<_>>();
        if previous.has_detached_builtin_models() || !target.has_detached_builtin_models()
            || self.legacy_paths().any(|path| !known.contains(path)) {
            return Err(INVALID.into());
        }
        Ok(())
    }
}

#[cfg(windows)]
mod windows {
    use std::{ffi::OsStr, path::Path};

    use yichen_file_native::{NativeDirectory, NativeError, ObjectSnapshot};

    use crate::tree;

    use super::*;
    use super::super::ROOT;

    const RECONCILE: &str = "maintenance.builtin_models.move_reconciliation_required";
    const COLLISION: &str = "maintenance.builtin_models.move_destination_exists";

    impl Entity {
        fn from_snapshot(snapshot: ObjectSnapshot) -> MaintenanceResult<Self> {
            let (volume, file_id) = snapshot.identity.id128_parts().ok_or(INVALID)?;
            Ok(Self { volume, file_id, created: snapshot.creation_time })
        }

        fn directory(directory: &NativeDirectory) -> MaintenanceResult<Self> {
            Self::from_snapshot(directory.snapshot().map_err(native)?)
        }
    }

    /// Called under the cold maintenance lease, before recording the recovery
    /// point. It may prepare ordinary directories but cannot move any file.
    pub(crate) fn prepare_model_move(installation: &Path, source: &Path,
        previous: &PortableRelease) -> MaintenanceResult<ModelMove> {
        let (install, legacy) = roots(installation, source)?;
        let stable = directory(&install, ROOT, false)?;
        let mut present = Vec::new();
        for row in super::super::legacy_files(previous) {
            let stable_path = stable_relative(&row.path).ok_or(INVALID)?;
            let (old_parent, old_leaf) = split(&row.path)?;
            let Some(parent) = directory(&legacy, old_parent, false)? else { continue; };
            let Some(file) = member(&parent, old_leaf)? else { continue; };
            if let Some(bank) = &stable {
                let (new_parent, new_leaf) = split(stable_path)?;
                if let Some(parent) = directory(bank, new_parent, false)? {
                    if member(&parent, new_leaf)?.is_some() { return Err(COLLISION.into()); }
                }
            }
            present.push((row.path, Entity::from_snapshot(file)?, Entity::directory(&parent)?));
        }
        let mut files = Vec::new();
        if !present.is_empty() {
            let bank = directory(&install, ROOT, true)?.ok_or(INVALID)?;
            for (legacy_path, file, legacy_parent) in present {
                let (new_parent, new_leaf) = split(stable_relative(&legacy_path).ok_or(INVALID)?)?;
                let parent = directory(&bank, new_parent, true)?.ok_or(INVALID)?;
                if member(&parent, new_leaf)?.is_some() { return Err(COLLISION.into()); }
                files.push(MoveFile { legacy_path, file, legacy_parent, stable_parent: Entity::directory(&parent)? });
            }
        }
        files.sort_unstable_by(|a, b| a.legacy_path.cmp(&b.legacy_path));
        let plan = ModelMove { schema_version: 1, files };
        plan.validate(Entity::directory(&install)?.volume)?;
        Ok(plan)
    }

    impl ModelMove {
        pub(crate) fn move_to_stable(&self, installation: &Path, source: &Path) -> MaintenanceResult<()> {
            self.reconcile(installation, source, true)
        }

        pub(crate) fn restore_legacy(&self, installation: &Path, source: &Path) -> MaintenanceResult<()> {
            self.reconcile(installation, source, false)
        }

        fn reconcile(&self, installation: &Path, source: &Path, forward: bool) -> MaintenanceResult<()> {
            if self.files.is_empty() { return Ok(()); }
            let (install, legacy) = roots(installation, source)?;
            self.validate(Entity::directory(&install)?.volume)?;
            let bank = directory(&install, ROOT, false)?.ok_or(RECONCILE)?;
            for entry in &self.files {
                let (old_parent, old_leaf) = split(&entry.legacy_path)?;
                let (new_parent, new_leaf) = split(stable_relative(&entry.legacy_path).ok_or(INVALID)?)?;
                let old = directory(&legacy, old_parent, false)?.ok_or(RECONCILE)?;
                let new = directory(&bank, new_parent, false)?.ok_or(RECONCILE)?;
                if Entity::directory(&old)? != entry.legacy_parent || Entity::directory(&new)? != entry.stable_parent {
                    return Err(RECONCILE.into());
                }
                let (from, from_leaf, to, to_leaf) = if forward { (&old, old_leaf, &new, new_leaf) }
                    else { (&new, new_leaf, &old, old_leaf) };
                let snapshot = match (member(from, from_leaf)?, member(to, to_leaf)?) {
                    (None, Some(observed)) if Entity::from_snapshot(observed)? == entry.file => continue,
                    (Some(observed), None) if Entity::from_snapshot(observed)? == entry.file => observed,
                    _ => return Err(RECONCILE.into()),
                };
                // Same-object, write-through NTFS rename; the active release
                // can commit only after the durable no-replace move.
                let moved = from.move_child_write_through(OsStr::new(from_leaf), snapshot, to, to_leaf).map_err(native)?;
                if Entity::from_snapshot(moved)? != entry.file { return Err(RECONCILE.into()); }
                let observed = member(to, to_leaf)?.map(Entity::from_snapshot).transpose()?;
                if observed.as_ref() != Some(&entry.file) || member(from, from_leaf)?.is_some() {
                    return Err(RECONCILE.into());
                }
            }
            Ok(())
        }
    }

    fn roots(installation: &Path, source: &Path) -> MaintenanceResult<(NativeDirectory, NativeDirectory)> {
        if tree::canonical_root(installation)? != installation || tree::canonical_root(source)? != source
            || (source != installation && source.parent() != Some(installation.join(crate::activation::SHORT_RELEASES_DIRECTORY).as_path())) {
            return Err(INVALID.into());
        }
        let install = NativeDirectory::open_trusted(installation).map_err(native)?;
        let old = NativeDirectory::open_trusted(source).map_err(native)?;
        Ok((install, old))
    }

    fn directory(root: &NativeDirectory, relative: &str, create: bool) -> MaintenanceResult<Option<NativeDirectory>> {
        let mut cursor = root.clone();
        for name in relative.split('/') {
            cursor = match cursor.open_directory(OsStr::new(name)) {
                Ok(directory) => directory,
                Err(NativeError::NotFound) if create => cursor.create_directory(name).map_err(native)?,
                Err(NativeError::NotFound) => return Ok(None),
                Err(error) => return Err(native(error)),
            };
        }
        Ok(Some(cursor))
    }

    fn member(parent: &NativeDirectory, leaf: &str) -> MaintenanceResult<Option<ObjectSnapshot>> {
        match parent.metadata(OsStr::new(leaf)) {
            Ok(snapshot) if !snapshot.directory => Ok(Some(snapshot)),
            Ok(_) => Err(INVALID.into()),
            Err(NativeError::NotFound) => Ok(None),
            Err(error) => Err(native(error)),
        }
    }

    fn split(relative: &str) -> MaintenanceResult<(&str, &str)> {
        relative.rsplit_once('/').ok_or_else(|| INVALID.into())
    }

    fn native(error: NativeError) -> String { format!("maintenance.builtin_models.native:{error}") }
}

#[cfg(windows)]
pub(crate) use windows::prepare_model_move;
