use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use yichen_file_native::{NativeCopySecurity, NativeDirectory};

use crate::MaintenanceResult;
use crate::tree::TreeInventory;

struct Member { relative: PathBuf, security: NativeCopySecurity }

pub(crate) struct CopySecurityPlan {
    members: Vec<Member>,
    source_root: NativeDirectory,
    target_root: NativeDirectory,
}

fn failure(stage: &str, error: impl std::fmt::Display) -> String {
    format!("maintenance.copy_failed:{stage}:{error}")
}

fn parent_directory(root: &NativeDirectory, cache: &mut BTreeMap<PathBuf, NativeDirectory>,
    relative: &Path) -> MaintenanceResult<NativeDirectory> {
    let mut directory = root.clone();
    let mut path = PathBuf::new();
    for component in relative.parent().ok_or("maintenance.copy_member_invalid")?.components() {
        let Component::Normal(name) = component else { return Err("maintenance.copy_member_invalid".into()); };
        path.push(name);
        directory = match cache.get(&path) {
            Some(existing) => existing.clone(),
            None => {
                let opened = directory.open_directory(name).map_err(|error| failure("dacl_parent", error))?;
                cache.insert(path.clone(), opened.clone());
                opened
            }
        };
    }
    Ok(directory)
}

impl CopySecurityPlan {
    pub(crate) fn capture(source: &Path, target: &Path, inventory: &TreeInventory) -> MaintenanceResult<Self> {
        let source_root = NativeDirectory::open_trusted(source).map_err(|error| failure("dacl_source_root", error))?;
        let target_root = NativeDirectory::open_trusted(target).map_err(|error| failure("dacl_target_root", error))?;
        let mut cache = BTreeMap::new();
        let mut directories = inventory.directories.iter().collect::<Vec<_>>();
        directories.sort_by_key(|path| path.matches('/').count());
        let entries = directories.into_iter().map(|path| (path, true))
            .chain(inventory.files.iter().map(|file| (&file.path, false)));
        let mut members = Vec::new();
        for (name, directory) in entries {
            let relative = PathBuf::from(name);
            crate::tree::robocopy_path(&source.join(&relative))?;
            crate::tree::robocopy_path(&target.join(&relative))?;
            let parent = parent_directory(&source_root, &mut cache, &relative)?;
            let security = parent.capture_child_copy_security(relative.file_name()
                .ok_or("maintenance.copy_member_invalid")?, directory)
                .map_err(|error| failure("dacl_capture", error))?;
            members.push(Member { relative, security });
        }
        Ok(Self { members, source_root, target_root })
    }

    pub(crate) fn apply_and_verify(&self) -> MaintenanceResult<()> {
        // Bind every observed DAT/inventory-qualified member before the first
        // security effect. Release these temporary parents before MAX opens.
        let qualified = {
            let mut target_parents = BTreeMap::new();
            let mut identities = Vec::new();
            for member in &self.members {
                let parent = parent_directory(&self.target_root, &mut target_parents, &member.relative)?;
                let snapshot = parent.metadata(member.relative.file_name()
                    .ok_or("maintenance.copy_member_invalid")?)
                    .map_err(|error| failure("dacl_qualify_target", error))?;
                identities.push(snapshot.identity);
            }
            identities
        };
        #[cfg(test)]
        if FAIL_NEXT_SECURITY_APPLICATION.with(|flag| flag.replace(false)) {
            return Err("maintenance.copy_failed:dacl_apply:injected_test_failure".into());
        }
        let mut target_parents = BTreeMap::new();
        let mut receipts = Vec::new();
        for (member, expected) in self.members.iter().zip(qualified) {
            let parent = parent_directory(&self.target_root, &mut target_parents, &member.relative)?;
            receipts.push(member.security.apply_to(&parent, expected)
                .map_err(|error| failure("dacl_apply", format_args!("{error}:member={}", member.relative.display())))?);
        }
        for receipt in &receipts { receipt.verify().map_err(|error| failure("dacl_verify", error))?; }
        // Both root handles retain their ancestor chains through all member effects.
        self.source_root.snapshot().map_err(|error| failure("dacl_source_root", error))?;
        self.target_root.snapshot().map_err(|error| failure("dacl_target_root", error))?;
        Ok(())
    }
}

#[cfg(test)]
std::thread_local! { static FAIL_NEXT_SECURITY_APPLICATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

#[cfg(test)]
pub(crate) fn with_security_failure<T>(run: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) { FAIL_NEXT_SECURITY_APPLICATION.with(|flag| flag.set(self.0)); }
    }
    let previous = FAIL_NEXT_SECURITY_APPLICATION.with(|flag| flag.replace(true));
    let _reset = Reset(previous);
    run()
}

#[cfg(test)]
mod tests;
