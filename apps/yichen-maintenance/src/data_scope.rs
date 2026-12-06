#[cfg(windows)]
use std::collections::BTreeSet;
use std::path::{Component, Components, Path};

use serde::{Deserialize, Serialize};

use crate::{MaintenanceResult, manifest::lower_hex};

pub(crate) const LEGACY_BROWSER_DIRECTORIES: [&str; 2] = ["browser-profile", "browser-service"];
pub(crate) const QUARANTINED_BROWSER_DIRECTORIES: [&str; 2] = [".browser-profile-retired-v1", ".browser-service-retired-v1"];
const RETIRED_BROWSER_DIRECTORIES: &[&str] = &[
    LEGACY_BROWSER_DIRECTORIES[0], LEGACY_BROWSER_DIRECTORIES[1],
    QUARANTINED_BROWSER_DIRECTORIES[0], QUARANTINED_BROWSER_DIRECTORIES[1],
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BackupDataScope {
    #[default]
    Full,
    IdentityWebviewLocalExceptionsV1,
    IdentityWebviewLocalExceptionsV2,
    IdentityWebviewLocalExceptionsV3,
    IdentityWebviewProfileRetainedV1,
    IdentityBrowserModuleV2RetainedV1,
    IdentityBrowserModuleV2AndComponentWebviewRetainedV1,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetainedWebviewMembers {
    pub(crate) directories: Vec<String>,
    pub(crate) files: Vec<String>,
}

impl RetainedWebviewMembers {
    pub(crate) fn is_empty(&self) -> bool { self.directories.is_empty() && self.files.is_empty() }
}

impl BackupDataScope {
    pub(crate) fn is_full(&self) -> bool { *self == Self::Full }

    pub(crate) fn retains_browser_module_v2(self) -> bool {
        matches!(self, Self::IdentityBrowserModuleV2RetainedV1 | Self::IdentityBrowserModuleV2AndComponentWebviewRetainedV1)
    }

    pub(crate) fn has_opaque_browser_roots(self) -> bool {
        self == Self::IdentityWebviewProfileRetainedV1 || self.retains_browser_module_v2()
    }

    pub(crate) fn snapshot_scope(self) -> Self {
        // Registration IDs bind the live directories, never a copied snapshot.
        // In the snapshot every component member must match the actual inventory.
        if self == Self::IdentityBrowserModuleV2AndComponentWebviewRetainedV1 {
            Self::IdentityBrowserModuleV2RetainedV1
        } else { self }
    }

    #[cfg(windows)]
    pub(crate) fn component_webview_leaf(self, relative: &Path) -> Option<&str> {
        if self != Self::IdentityBrowserModuleV2AndComponentWebviewRetainedV1 { return None; }
        let mut parts = relative.components();
        for name in ["module-staging", "component-realms", "managed-v1"] {
            if next_name(&mut parts) != Some(name) { return None; }
        }
        let leaf = next_name(&mut parts)?;
        (lower_hex(leaf.strip_prefix("local-")?, 48) && next_name(&mut parts) == Some("EBWebView")
            && parts.next().is_none()).then_some(leaf)
    }

    pub(crate) fn retains_live_component_webview(self, root: &Path, relative: &Path) -> bool {
        #[cfg(windows)]
        { self.component_webview_leaf(relative).is_some_and(|leaf| component_profile::registered(root, leaf)) }
        #[cfg(not(windows))]
        { let _ = (self, root, relative); false }
    }

    pub(crate) fn excludes_directory(self, relative: &Path) -> bool {
        if self.is_full() { return false; }
        if self.has_opaque_browser_roots() {
            return matches!(self.browser_boundary(relative), Some(BrowserBoundary::OpaqueRoot | BrowserBoundary::RetiredRoot));
        }
        let Some(mut tail) = default_profile_tail(relative) else { return false; };
        let directory = (next_name(&mut tail), next_name(&mut tail));
        tail.next().is_none() && match directory {
            (Some("Cache"), Some("Cache_Data")) | (Some("Shared Dictionary"), Some("cache")) => true,
            (Some("Cache"), Some("No_Vary_Search")) => matches!(self,
                Self::IdentityWebviewLocalExceptionsV2 | Self::IdentityWebviewLocalExceptionsV3),
            _ => false,
        }
    }

    pub(crate) fn excludes_file(self, relative: &Path) -> bool {
        if self.is_full() { return false; }
        if self.has_opaque_browser_roots() { return self.retains_retired_browser_entry(relative); }
        let Some(mut tail) = default_profile_tail(relative) else { return false; };
        let directory = next_name(&mut tail);
        let Some(name) = next_name(&mut tail) else { return false; };
        tail.next().is_none() && match directory {
            Some("Network") => ["SCT Auditing Pending Reports", "TransportSecurity"].iter().any(|prefix|
                name.strip_prefix(*prefix).and_then(|suffix| suffix.strip_suffix(".tmp")).is_some_and(is_uuid)),
            // The metadata DB and its SQLite sidecars belong to the retained disk cache.
            Some("Shared Dictionary") => self == Self::IdentityWebviewLocalExceptionsV3
                && matches!(name, "db" | "db-journal" | "db-wal" | "db-shm"),
            _ => false,
        }
    }

    pub(crate) fn validate_entry(self, relative: &Path, directory: bool) -> Result<(), &'static str> {
        if self.has_opaque_browser_roots() {
            match self.browser_boundary(relative) {
                Some(BrowserBoundary::Alias) => return Err("maintenance.retained_profile_alias_not_supported"),
                Some(BrowserBoundary::OpaqueDescendant) => return Err("maintenance.retained_profile_boundary_violated"),
                Some(BrowserBoundary::RetiredRoot) => return Ok(()),
                Some(_) if !directory => return Err("maintenance.directory_expected"),
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn retains_retired_browser_entry(self, relative: &Path) -> bool {
        self.retains_browser_module_v2()
            && self.browser_boundary(relative) == Some(BrowserBoundary::RetiredRoot)
    }

    pub(crate) fn admits_snapshot_member(self, name: &str, directory: bool) -> bool {
        let relative = Path::new(name);
        if self.has_opaque_browser_roots()
            && (name.contains(['\\', ':', '\0']) || name.split('/').any(|part| matches!(part, "" | "." | ".."))
                || self.validate_entry(relative, directory).is_err())
        {
            return false;
        }
        !(if directory { self.excludes_directory(relative) } else { self.excludes_file(relative) })
    }

    #[cfg(windows)]
    pub(crate) fn opaque_directory_names_below(self, parent: &Path) -> &'static [&'static str] {
        if !self.has_opaque_browser_roots() { return &[]; }
        match (self.snapshot_scope(), self.browser_boundary(parent)) {
            (Self::IdentityWebviewProfileRetainedV1, Some(BrowserBoundary::Identity)) => &[LEGACY_BROWSER_DIRECTORIES[0]],
            (Self::IdentityBrowserModuleV2RetainedV1, Some(BrowserBoundary::Identity)) => RETIRED_BROWSER_DIRECTORIES,
            (Self::IdentityBrowserModuleV2RetainedV1, Some(BrowserBoundary::ModuleV2)) => &["profile"],
            _ => &[],
        }
    }

    #[cfg(windows)]
    pub(crate) fn retired_browser_names_below(self, parent: &Path) -> &'static [&'static str] {
        if self.retains_browser_module_v2() && self.browser_boundary(parent) == Some(BrowserBoundary::Identity) {
            self.opaque_directory_names_below(parent)
        } else { &[] }
    }

    fn browser_boundary(self, path: &Path) -> Option<BrowserBoundary> {
        let mut parts = path.components();
        let root = next_name(&mut parts)?;
        if !reserved_name(root, "identities") { return None; }
        if root != "identities" { return Some(BrowserBoundary::Alias); }
        let Some(identity) = next_name(&mut parts) else { return Some(BrowserBoundary::Identities); };
        let bare = identity.trim_end_matches(['.', ' ']);
        if bare.len() != 64 || !bare.bytes().all(|byte| byte.is_ascii_hexdigit()) { return None; }
        if !lower_hex(identity, 64) { return Some(BrowserBoundary::Alias); }
        let Some(leaf) = next_name(&mut parts) else { return Some(BrowserBoundary::Identity); };
        if self.retains_browser_module_v2() {
            if let Some(name) = RETIRED_BROWSER_DIRECTORIES.iter().find(|name| reserved_name(leaf, name)) {
                let boundary = opaque_boundary(leaf, name, parts);
                return Some(if boundary == BrowserBoundary::OpaqueRoot { BrowserBoundary::RetiredRoot } else { boundary });
            }
            if reserved_name(leaf, "browser-module-v2") {
                if leaf != "browser-module-v2" { return Some(BrowserBoundary::Alias); }
                let Some(child) = next_name(&mut parts) else { return Some(BrowserBoundary::ModuleV2); };
                if reserved_name(child, "profile") {
                    return Some(opaque_boundary(child, "profile", parts));
                }
            }
        } else if reserved_name(leaf, LEGACY_BROWSER_DIRECTORIES[0]) {
            return Some(opaque_boundary(leaf, LEGACY_BROWSER_DIRECTORIES[0], parts));
        }
        None
    }

    #[cfg(windows)]
    pub(crate) fn retained_ancestors(self, retained: &RetainedWebviewMembers) -> MaintenanceResult<BTreeSet<String>> {
        let mut ancestors = BTreeSet::new();
        for (entries, directories) in [(&retained.directories, true), (&retained.files, false)] {
            if entries.windows(2).any(|pair| pair[0] >= pair[1]) {
                return Err("maintenance.data_scope_retained_members_invalid".into());
            }
            for relative in entries {
                let path = Path::new(relative);
                if relative.contains('\\') || relative.split('/').any(|part| matches!(part, "" | "." | ".."))
                    || !(if directories { self.excludes_directory(path) } else { self.excludes_file(path) }) {
                    return Err("maintenance.data_scope_retained_members_invalid".into());
                }
                ancestors.extend(relative.match_indices('/').map(|(separator, _)| relative[..separator].to_owned()));
            }
        }
        Ok(ancestors)
    }
}

fn next_name<'a>(parts: &mut Components<'a>) -> Option<&'a str> {
    match parts.next()? { Component::Normal(name) => name.to_str(), _ => None }
}

#[derive(PartialEq, Eq)]
enum BrowserBoundary { Identities, Identity, ModuleV2, OpaqueRoot, RetiredRoot, OpaqueDescendant, Alias }

fn reserved_name(actual: &str, exact: &str) -> bool {
    let actual = actual.trim_end_matches(['.', ' ']);
    actual.eq_ignore_ascii_case(exact)
        || !actual.is_ascii() && actual.to_uppercase().eq_ignore_ascii_case(exact)
}

fn opaque_boundary(actual: &str, exact: &str, mut tail: Components<'_>) -> BrowserBoundary {
    if actual != exact { BrowserBoundary::Alias }
    else if tail.next().is_some() { BrowserBoundary::OpaqueDescendant }
    else { BrowserBoundary::OpaqueRoot }
}

fn default_profile_tail(path: &Path) -> Option<Components<'_>> {
    let mut parts = path.components();
    if next_name(&mut parts) != Some("identities") || !lower_hex(next_name(&mut parts)?, 64)
        || next_name(&mut parts) != Some("browser-profile") || next_name(&mut parts) != Some("EBWebView")
        || next_name(&mut parts) != Some("Default") {
        return None;
    }
    Some(parts)
}

fn is_uuid(value: &str) -> bool {
    value.len() == 36 && value.bytes().enumerate().all(|(index, byte)|
        if matches!(index, 8 | 13 | 18 | 23) { byte == b'-' } else { byte.is_ascii_hexdigit() })
}

#[cfg(windows)]
mod component_profile {
    use std::{ffi::OsStr, path::Path};
    use serde::Deserialize;
    use yichen_file_native::{NativeDirectory, ObjectIdentity, ObjectSnapshot};

    const MAX_REGISTRATION_BYTES: u64 = 4096;

    // Read-only consumer of the desktop component-profile-registration.v1 record.
    // An absent, damaged, or stale record provides no authority to skip data.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Registration {
        format: String,
        profile_leaf: String,
        owner_directory: Binding,
        managed_directory: Binding,
        profile_directory: Binding,
        registered_at_unix_ms: u64,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Binding { identity: Identity, creation_time_100ns: i64 }

    #[derive(Deserialize)]
    #[serde(tag = "scheme", deny_unknown_fields)]
    enum Identity {
        #[serde(rename = "windows_file_id128")]
        Id128 { volume: u64, file_id: [u8; 16] },
        #[serde(rename = "windows_file_index64")]
        Index64 { volume: u32, file_index: u64 },
    }

    impl Binding {
        fn matches(&self, current: ObjectSnapshot) -> bool {
            let identity = match self.identity {
                Identity::Id128 { volume, file_id } if volume != 0 && file_id != [0; 16] =>
                    ObjectIdentity::WindowsFileId128 { volume, file_id },
                Identity::Index64 { volume, file_index } if volume != 0 && file_index != 0 =>
                    ObjectIdentity::WindowsFileIndex64 { volume, file_index },
                _ => return false,
            };
            self.creation_time_100ns > 0 && current.creation_time == self.creation_time_100ns
                && identity == current.identity
        }
    }

    fn ordinary(snapshot: ObjectSnapshot, directory: bool) -> bool {
        const UNSAFE_ATTRIBUTES: u32 = 0x1 | 0x400 | 0x1000 | 0x40000 | 0x400000;
        snapshot.directory == directory && snapshot.attributes & UNSAFE_ATTRIBUTES == 0
    }

    pub(super) fn registered(root: &Path, leaf: &str) -> bool {
        prove_registration(root, leaf).unwrap_or(false)
    }

    fn prove_registration(root: &Path, leaf: &str) -> Option<bool> {
        let owner = NativeDirectory::open_trusted(&root.join("module-staging/component-realms")).ok()?;
        let name = OsStr::new("managed-v1");
        let managed = owner.open_directory(name).ok()?;
        let managed_snapshot = managed.snapshot().ok()?;
        // Native private control verifies the local owner-only DACL. All opens
        // are exact and reject reparses; the registration must be single-link.
        let _private = owner.open_private_directory(name, managed_snapshot.identity).ok()?;
        let profile = managed.open_directory(OsStr::new(leaf)).ok()?;
        let profile_snapshot = profile.snapshot().ok()?;
        if !ordinary(profile_snapshot, true) { return None; }
        let mut record = managed.open_file(OsStr::new(&format!("{leaf}.registration-v1.json")), false).ok()?;
        let snapshot = record.snapshot().ok()?;
        if !ordinary(snapshot, false) || !(1..=MAX_REGISTRATION_BYTES).contains(&snapshot.length) { return None; }
        let bytes = record.read_range(snapshot, 0, snapshot.length as u32).ok()?;
        let record: Registration = serde_json::from_slice(&bytes).ok()?;
        Some(record.format == "yichen.component-profile-registration.v1" && record.profile_leaf == leaf
            && record.registered_at_unix_ms > 0 && record.owner_directory.matches(owner.snapshot().ok()?)
            && record.managed_directory.matches(managed_snapshot) && record.profile_directory.matches(profile_snapshot))
    }
}

#[cfg(test)]
pub(crate) mod tests;
