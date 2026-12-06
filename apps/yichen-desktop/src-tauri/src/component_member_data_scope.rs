#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use data_encoding::BASE32_NOPAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_components::NetworkComponentInstanceOwner;
pub(crate) use yichen_contracts::NativeMemberComponentProjectionObject as MemberAnnotationObject;
use yichen_contracts::NativeMemberComponentProjectionSelector;

const MEMBER_PROJECTION_DIRECTORY: &str = "component-member-projections-v1";
const COMPACT_MEMBER_PROJECTION_DIRECTORY: &str = "m2";

#[derive(Clone, Copy)]
enum MemberStorageLayout {
    Legacy,
    Compact,
}

/// Host-local storage identity, independent of a device, view or temporary instance.
/// Remote construction uses the captured host and authenticated network owner.
/// Native management uses the authenticated local owner and an explicit data selector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberComponentDataScope {
    host_person_id: String,
    workspace_id: String,
    member_id: String,
    component_id: String,
}

impl MemberComponentDataScope {
    pub(crate) fn from_network_owner(
        host_person_id: &str,
        owner: &NetworkComponentInstanceOwner,
    ) -> Result<Self, &'static str> {
        owner
            .validate()
            .map_err(|_| "component.member_data_actor_invalid")?;
        Self::from_native_owner(
            host_person_id,
            &owner.workspace_id,
            owner
                .member_id
                .as_deref()
                .ok_or("component.member_data_member_required")?,
            &owner.component_id,
        )
    }

    /// Selects host-local results; the caller retains the original native identity/tool guard.
    /// A member session, device or temporary instance is not required for local management.
    pub(crate) fn from_native_owner(
        host_person_id: &str,
        workspace_id: &str,
        member_id: &str,
        component_id: &str,
    ) -> Result<Self, &'static str> {
        let scope = Self {
            host_person_id: host_person_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
            member_id: member_id.to_owned(),
            component_id: component_id.to_owned(),
        };
        scope.validate()?;
        Ok(scope)
    }

    pub(crate) fn from_native_projection(
        host_person_id: &str,
        selector: &NativeMemberComponentProjectionSelector,
        component_id: &str,
    ) -> Result<Self, &'static str> {
        selector
            .validate()
            .map_err(|_| "component.member_data_scope_invalid")?;
        Self::from_native_owner(
            host_person_id,
            &selector.workspace_id,
            &selector.member_id,
            component_id,
        )
    }

    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if !lower_hex(&self.host_person_id, 64)
            || !lower_hex(&self.member_id, 32)
            || self.member_id.bytes().all(|byte| byte == b'0')
            || self.workspace_id.is_empty()
            || self.workspace_id.len() > 128
            || !self.workspace_id.is_ascii()
            || self
                .workspace_id
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
            || !component_namespace(&self.component_id)
        {
            return Err("component.member_data_scope_invalid");
        }
        Ok(())
    }

    pub(crate) fn component_id(&self) -> &str {
        &self.component_id
    }

    pub(crate) fn member_id(&self) -> &str {
        &self.member_id
    }

    pub(crate) fn component_root(
        &self,
        identities_root: &Path,
        create: bool,
    ) -> Result<Option<PathBuf>, &'static str> {
        self.resolved_component_root(identities_root, create)
            .map(|resolved| resolved.map(|(path, _)| path))
    }

    fn resolved_component_root(
        &self,
        identities_root: &Path,
        create: bool,
    ) -> Result<Option<(PathBuf, MemberStorageLayout)>, &'static str> {
        self.validate()?;
        let root = verified_root(identities_root)?;
        // A projection cannot create or substitute a missing native owner identity.
        let host = root.join(&self.host_person_id);
        if !checked_directory(&root, &host, false)? {
            return Err("component.member_data_host_unavailable");
        }
        let legacy_segments = [
            MEMBER_PROJECTION_DIRECTORY.to_owned(),
            hex_identifier(&self.workspace_id),
            hex_identifier(&self.member_id),
            self.component_id.clone(),
        ];
        let compact_segments = [
            COMPACT_MEMBER_PROJECTION_DIRECTORY.to_owned(),
            self.storage_key(),
        ];
        // The old hex expansion can exceed Windows' per-segment limit.
        let legacy = if cfg!(windows) && legacy_segments.iter().any(|segment| segment.len() > 255) {
            None
        } else {
            checked_subdirectories(&root, &host, &legacy_segments, false)?
        };
        let compact = checked_subdirectories(&root, &host, &compact_segments, false)?;
        // Reuse an existing layout without moving data or hiding a competing store.
        match (legacy, compact) {
            (Some(_), Some(_)) => Err("component.member_data_layout_conflict"),
            (Some(path), None) => Ok(Some((path, MemberStorageLayout::Legacy))),
            (None, Some(path)) => Ok(Some((path, MemberStorageLayout::Compact))),
            (None, None) if !create => Ok(None),
            (None, None) => checked_subdirectories(&root, &host, &compact_segments, true)
                .map(|path| path.map(|path| (path, MemberStorageLayout::Compact))),
        }
    }

    fn storage_key(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(b"yichen.member-component-storage.v2\0");
        for field in [
            &self.host_person_id,
            &self.workspace_id,
            &self.member_id,
            &self.component_id,
        ] {
            digest.update((field.len() as u32).to_be_bytes());
            digest.update(field.as_bytes());
        }
        BASE32_NOPAD.encode(&digest.finalize()).to_ascii_lowercase()
    }

    pub(crate) fn user_data_root(
        &self,
        identities_root: &Path,
        create: bool,
    ) -> Result<Option<PathBuf>, &'static str> {
        self.child_root(identities_root, "user-data", create)
    }

    fn child_root(
        &self,
        identities_root: &Path,
        child: &str,
        create: bool,
    ) -> Result<Option<PathBuf>, &'static str> {
        let Some(component) = self.component_root(identities_root, create)? else {
            return Ok(None);
        };
        let root = verified_root(identities_root)?;
        let child = component.join(child);
        checked_directory(&root, &child, create).map(|exists| exists.then_some(child))
    }
}

fn annotation_object_directory(object: &MemberAnnotationObject) -> &'static str {
    match object {
        MemberAnnotationObject::ReaderDocumentSha256 { .. } => "reader-document-sha256",
        MemberAnnotationObject::VideoContentSha256 { .. } => "video-content-sha256",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberAnnotationScope {
    component: MemberComponentDataScope,
    object: MemberAnnotationObject,
}

impl MemberAnnotationScope {
    pub(crate) fn new(
        component: MemberComponentDataScope,
        object: MemberAnnotationObject,
    ) -> Result<Self, &'static str> {
        let scope = Self { component, object };
        scope.validate()?;
        Ok(scope)
    }

    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        self.component.validate()?;
        self.object
            .validate_for_component(self.component.component_id())
            .map_err(|_| "component.member_annotation_object_invalid")
    }

    pub(crate) fn snapshot_path(
        &self,
        identities_root: &Path,
        create: bool,
    ) -> Result<Option<PathBuf>, &'static str> {
        self.validate()?;
        let Some((component, layout)) = self
            .component
            .resolved_component_root(identities_root, create)?
        else {
            return Ok(None);
        };
        let root = verified_root(identities_root)?;
        let segments = match layout {
            MemberStorageLayout::Legacy => vec![
                "annotations".to_owned(),
                annotation_object_directory(&self.object).to_owned(),
            ],
            MemberStorageLayout::Compact => vec!["a".to_owned()],
        };
        let Some(mut path) = checked_subdirectories(&root, &component, &segments, create)? else {
            return Ok(None);
        };
        path.push(match layout {
            MemberStorageLayout::Legacy => format!("{}.v1.json", self.object.sha256()),
            MemberStorageLayout::Compact => format!("{}.json", self.object.sha256()),
        });
        Ok(Some(path))
    }
}

fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn component_namespace(value: &str) -> bool {
    value.len() <= 128
        && value.split('.').count() >= 2
        && value.split('.').all(|segment| {
            !segment.is_empty()
                && segment.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'_' | b'-')
                })
        })
}

fn hex_identifier(value: &str) -> String {
    value
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn verified_root(path: &Path) -> Result<PathBuf, &'static str> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| "component.member_data_root_unavailable")?;
    if !path.is_absolute() || unsafe_directory_metadata(&metadata) {
        return Err("component.member_data_path_unsafe");
    }
    path.canonicalize()
        .map_err(|_| "component.member_data_root_unavailable")
}

fn checked_subdirectories(
    root: &Path,
    parent: &Path,
    segments: &[String],
    create: bool,
) -> Result<Option<PathBuf>, &'static str> {
    let mut path = parent.to_path_buf();
    for segment in segments {
        path.push(segment);
        if !checked_directory(root, &path, create)? {
            return Ok(None);
        }
    }
    Ok(Some(path))
}

fn checked_directory(root: &Path, path: &Path, create: bool) -> Result<bool, &'static str> {
    if !path.starts_with(root) {
        return Err("component.member_data_path_unsafe");
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if unsafe_directory_metadata(&metadata) => {
            return Err("component.member_data_path_unsafe");
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !create => return Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|_| "component.member_data_write_failed")?;
            let metadata =
                fs::symlink_metadata(path).map_err(|_| "component.member_data_write_failed")?;
            if unsafe_directory_metadata(&metadata) {
                return Err("component.member_data_path_unsafe");
            }
        }
        Err(_) => return Err("component.member_data_read_failed"),
    }
    let canonical = path
        .canonicalize()
        .map_err(|_| "component.member_data_read_failed")?;
    if !canonical.starts_with(root) {
        return Err("component.member_data_path_unsafe");
    }
    Ok(true)
}

fn unsafe_directory_metadata(metadata: &fs::Metadata) -> bool {
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
#[path = "component_member_data_scope_tests.rs"]
mod tests;
