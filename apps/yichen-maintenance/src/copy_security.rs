use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use sha2::{Digest, Sha256};
use yichen_file_native::{NativeCopySecurity, NativeDirectory, NativePrivateCopyDirectory};

use crate::MaintenanceResult;
use crate::tree::TreeInventory;

struct Member { relative: PathBuf, directory: bool, security: NativeCopySecurity }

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
            members.push(Member { relative, directory, security });
        }
        Ok(Self { members, source_root, target_root })
    }

    pub(crate) fn member_dacl_sha256(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(b"yichen.p17-recovery-member-dacl.v1\0");
        for member in &self.members {
            digest.update(member.relative.to_string_lossy().as_bytes());
            digest.update([0]);
            digest.update(member.security.dacl_fingerprint());
        }
        format!("{:x}", digest.finalize())
    }

    pub(crate) fn bind_private_target(&mut self, target: &NativePrivateCopyDirectory) -> MaintenanceResult<()> {
        let identity = |root: &NativeDirectory| root.snapshot().map(|value| value.identity)
            .map_err(|error| failure("private_target_identity", error));
        if identity(&self.target_root)? != identity(target.directory())? {
            return Err("maintenance.copy_root_identity_changed".into());
        }
        self.target_root = target.directory().clone();
        Ok(())
    }

    pub(crate) fn apply_and_verify(&self, durable: bool, private_target: Option<&NativePrivateCopyDirectory>) -> MaintenanceResult<()> {
        // Bind every observed DAT/inventory-qualified member before the first
        // security effect. Release these temporary parents before MAX opens.
        let qualified = {
            let mut target_parents = BTreeMap::new();
            let mut identities = Vec::new();
            for member in &self.members {
                let parent = parent_directory(&self.target_root, &mut target_parents, &member.relative)?;
                let name = member.relative.file_name().ok_or("maintenance.copy_member_invalid")?;
                let snapshot = if private_target.is_some() {
                    parent.verify_private_copy_child(name, member.directory)
                        .map_err(|error| failure("dacl_private_child", error))?
                } else {
                    parent.metadata(name).map_err(|error| failure("dacl_qualify_target", error))?
                };
                identities.push(snapshot.identity);
            }
            identities
        };
        #[cfg(test)]
        if SECURITY_APPLICATION_FAILURE.with(|counter| match counter.get() {
            None => false,
            Some(0) => { counter.set(None); true }
            Some(remaining) => { counter.set(Some(remaining - 1)); false }
        }) {
            return Err("maintenance.copy_failed:dacl_apply:injected_test_failure".into());
        }
        let mut target_parents = BTreeMap::new();
        let mut receipts = Vec::new();
        for (member, expected) in self.members.iter().zip(qualified) {
            let parent = parent_directory(&self.target_root, &mut target_parents, &member.relative)?;
            let receipt = if let Some(private) = private_target { member.security.apply_private_copy(private, &parent, expected, durable) }
                else if durable { member.security.apply_to_durable(&parent, expected) }
                else { member.security.apply_to(&parent, expected) };
            receipts.push(receipt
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
std::thread_local! { static SECURITY_APPLICATION_FAILURE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) }; }

#[cfg(test)]
pub(crate) fn with_security_failure<T>(run: impl FnOnce() -> T) -> T {
    with_security_failure_after(0, run)
}

#[cfg(test)]
pub(crate) fn with_security_failure_after<T>(completed_copies: usize, run: impl FnOnce() -> T) -> T {
    struct Reset(Option<usize>);
    impl Drop for Reset {
        fn drop(&mut self) { SECURITY_APPLICATION_FAILURE.with(|counter| counter.set(self.0)); }
    }
    let previous = SECURITY_APPLICATION_FAILURE.with(|counter| counter.replace(Some(completed_copies)));
    let _reset = Reset(previous);
    run()
}

#[cfg(test)]
mod tests;
