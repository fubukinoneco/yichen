#![forbid(unsafe_code)]

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::State;
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, NativeMemberComponentProjectionSelector,
};

use crate::auth::DesktopIdentityState;
use crate::component_host::DesktopComponentState;
use crate::component_instance_persistence::activation_unsafe_entry;
use crate::component_member_data_scope::MemberComponentDataScope;
use crate::ipc;

#[path = "component_user_data_bulk.rs"]
pub(crate) mod bulk;
#[path = "component_user_data_loan.rs"]
pub(crate) mod loan;
#[path = "component_user_data_member.rs"]
mod member;

pub(crate) const COMPONENT_USER_DATA_PACKAGE_ID: &str = "yichen.component_user_data";
pub(crate) const COMPONENT_USER_DATA_LIST_COMMAND: &str = "component.user_data.list";
pub(crate) const COMPONENT_USER_DATA_READ_COMMAND: &str = "component.user_data.read";
pub(crate) const COMPONENT_USER_DATA_ATOMIC_REPLACE_COMMAND: &str =
    "component.user_data.atomic_replace";
pub(crate) const COMPONENT_USER_DATA_DELETE_COMMAND: &str = "component.user_data.delete";

const COMPONENT_USER_DATA_CONTRACT_VERSION: u16 = 1;
// Numeric byte arrays expand in the JSON command envelope; this keeps the
// serialized read result below the platform's 1 MiB standard-tool ceiling.
const MAX_FILE_BYTES: usize = 240 * 1024;
const MAX_LIST_ENTRIES: usize = 4_096;
static NEXT_WRITE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub(crate) struct DesktopComponentUserDataState {
    identities_root: PathBuf,
    operation: Arc<Mutex<()>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ComponentUserDataEntryKind {
    File,
    Directory,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ComponentUserDataEntry {
    pub name: String,
    pub kind: ComponentUserDataEntryKind,
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ComponentUserDataListResult {
    pub entries: Vec<ComponentUserDataEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ComponentUserDataReadResult {
    pub bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ComponentUserDataMutationResult {
    pub applied: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ComponentUserDataPathRequest {
    contract_version: u16,
    component_id: String,
    instance_id: String,
    relative_path: String,
    #[serde(default)]
    member_projection: Option<NativeMemberComponentProjectionSelector>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ComponentUserDataWriteRequest {
    contract_version: u16,
    component_id: String,
    instance_id: String,
    relative_path: String,
    bytes: Vec<u8>,
    #[serde(default)]
    member_projection: Option<NativeMemberComponentProjectionSelector>,
}

impl DesktopComponentUserDataState {
    pub(crate) fn blank_data_path(&self, person: &str, id: &str, create: bool) -> Result<String, &'static str> {
        let _guard = self.operation.lock().map_err(|_| "component.user_data_state_unavailable")?;
        let path = if create {
            let path = self.ensure_component_root(person, id)?;
            // An interrupted publication can leave an empty directory, not ownership of existing data.
            let first = fs::read_dir(&path)
                .and_then(|mut entries| entries.next().transpose())
                .map_err(|_| "component.user_data_read_failed")?;
            if first.is_some() {
                return Err("component.blank_data_conflict");
            }
            path
        } else {
            self.existing_component_root(person, id)?.ok_or("component.blank_data_missing")?
        };
        let value = path.to_str().ok_or("component.user_data_path_unsafe")?;
        #[cfg(windows)]
        {
            if let Some(unc) = value.strip_prefix(r"\\?\UNC\") { return Ok(format!(r"\\{unc}")); }
            if let Some(dos) = value.strip_prefix(r"\\?\")
                && dos.as_bytes().get(1..3) == Some(b":\\") { return Ok(dos.into()); }
        }
        Ok(value.into())
    }
    pub(crate) fn new(identities_root: PathBuf) -> Result<Self, &'static str> {
        let metadata = fs::symlink_metadata(&identities_root)
            .map_err(|_| "component.user_data_root_unavailable")?;
        if activation_unsafe_entry(&metadata) || !metadata.is_dir() {
            return Err("component.user_data_root_unsafe");
        }
        let identities_root = identities_root
            .canonicalize()
            .map_err(|_| "component.user_data_root_unavailable")?;
        Ok(Self {
            identities_root,
            operation: Arc::new(Mutex::new(())),
        })
    }

    fn list(
        &self,
        person_id: &str,
        component_id: &str,
        relative_path: &str,
    ) -> Result<ComponentUserDataListResult, &'static str> {
        let _operation = self
            .operation
            .lock()
            .map_err(|_| "component.user_data_state_unavailable")?;
        let root = self.existing_component_root(person_id, component_id)?;
        list_from_root(root.as_deref(), relative_path)
    }

    fn read(
        &self,
        person_id: &str,
        component_id: &str,
        relative_path: &str,
    ) -> Result<ComponentUserDataReadResult, &'static str> {
        let _operation = self
            .operation
            .lock()
            .map_err(|_| "component.user_data_state_unavailable")?;
        let root = self.existing_component_root(person_id, component_id)?;
        read_from_root(root.as_deref(), relative_path)
    }

    fn atomic_replace(
        &self,
        person_id: &str,
        component_id: &str,
        relative_path: &str,
        bytes: &[u8],
    ) -> Result<(), &'static str> {
        if bytes.len() > MAX_FILE_BYTES {
            return Err("component.user_data_file_too_large");
        }
        let _operation = self
            .operation
            .lock()
            .map_err(|_| "component.user_data_state_unavailable")?;
        let root = self.ensure_component_root(person_id, component_id)?;
        atomic_replace_in_root(&root, relative_path, bytes)
    }

    fn delete(
        &self,
        person_id: &str,
        component_id: &str,
        relative_path: &str,
    ) -> Result<(), &'static str> {
        let _operation = self
            .operation
            .lock()
            .map_err(|_| "component.user_data_state_unavailable")?;
        let root = self.existing_component_root(person_id, component_id)?;
        delete_from_root(root.as_deref(), relative_path)
    }

    fn existing_component_root(
        &self,
        person_id: &str,
        component_id: &str,
    ) -> Result<Option<PathBuf>, &'static str> {
        validate_person_id(person_id)?;
        validate_component_id(component_id)?;
        let person = self.identities_root.join(person_id);
        if !plain_directory_exists(&person)? {
            return Ok(None);
        }
        let data = person.join("component-user-data");
        if !plain_directory_exists(&data)? {
            return Ok(None);
        }
        let component = data.join(component_id);
        if plain_directory_exists(&component)? {
            Ok(Some(component))
        } else {
            Ok(None)
        }
    }

    fn ensure_component_root(
        &self,
        person_id: &str,
        component_id: &str,
    ) -> Result<PathBuf, &'static str> {
        validate_person_id(person_id)?;
        validate_component_id(component_id)?;
        let person = self.identities_root.join(person_id);
        ensure_plain_directory(&person)?;
        let data = person.join("component-user-data");
        ensure_plain_directory(&data)?;
        let component = data.join(component_id);
        ensure_plain_directory(&component)?;
        Ok(component)
    }
}

fn list_from_root(
    root: Option<&Path>,
    relative_path: &str,
) -> Result<ComponentUserDataListResult, &'static str> {
    let Some(root) = root else {
        return Ok(ComponentUserDataListResult {
            entries: Vec::new(),
        });
    };
    let target = existing_relative_target(root, relative_path, true)?;
    let metadata = match fs::symlink_metadata(&target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ComponentUserDataListResult {
                entries: Vec::new(),
            });
        }
        Err(_) => return Err("component.user_data_read_failed"),
    };
    if activation_unsafe_entry(&metadata) || !metadata.is_dir() {
        return Err("component.user_data_path_unsafe");
    }
    let mut entries = Vec::new();
    for entry in fs::read_dir(&target).map_err(|_| "component.user_data_read_failed")? {
        let entry = entry.map_err(|_| "component.user_data_read_failed")?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "component.user_data_path_unsafe")?;
        if name.starts_with("__yichen_") {
            continue;
        }
        let metadata =
            fs::symlink_metadata(entry.path()).map_err(|_| "component.user_data_read_failed")?;
        if activation_unsafe_entry(&metadata) {
            return Err("component.user_data_path_unsafe");
        }
        let (kind, size_bytes) = if metadata.is_file() {
            (ComponentUserDataEntryKind::File, Some(metadata.len()))
        } else if metadata.is_dir() {
            (ComponentUserDataEntryKind::Directory, None)
        } else {
            return Err("component.user_data_path_unsafe");
        };
        entries.push(ComponentUserDataEntry {
            name,
            kind,
            size_bytes,
        });
        if entries.len() > MAX_LIST_ENTRIES {
            return Err("component.user_data_list_too_large");
        }
    }
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(ComponentUserDataListResult { entries })
}

fn read_from_root(
    root: Option<&Path>,
    relative_path: &str,
) -> Result<ComponentUserDataReadResult, &'static str> {
    let Some(root) = root else {
        return Ok(ComponentUserDataReadResult { bytes: None });
    };
    let target = existing_relative_target(root, relative_path, false)?;
    let metadata = match fs::symlink_metadata(&target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ComponentUserDataReadResult { bytes: None });
        }
        Err(_) => return Err("component.user_data_read_failed"),
    };
    if activation_unsafe_entry(&metadata) || !metadata.is_file() {
        return Err("component.user_data_path_unsafe");
    }
    if metadata.len() > MAX_FILE_BYTES as u64 {
        return Err("component.user_data_file_too_large");
    }
    let bytes = fs::read(target).map_err(|_| "component.user_data_read_failed")?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err("component.user_data_file_too_large");
    }
    Ok(ComponentUserDataReadResult { bytes: Some(bytes) })
}

fn atomic_replace_in_root(
    root: &Path,
    relative_path: &str,
    bytes: &[u8],
) -> Result<(), &'static str> {
    atomic_replace_in_root_with_commit(root, relative_path, bytes, || Ok(()))
}

fn atomic_replace_in_root_with_commit<G>(
    root: &Path,
    relative_path: &str,
    bytes: &[u8],
    before_commit: impl FnOnce() -> Result<G, &'static str>,
) -> Result<(), &'static str> {
    atomic_replace_in_root_with_publish(
        root,
        relative_path,
        bytes,
        before_commit,
        |source, target| publish_component_user_data_file(source, target, true),
    )
}

fn publish_component_user_data_file(
    source: &Path,
    target: &Path,
    replace: bool,
) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        yichen_webview_native::durable_move(source, target, replace)
    }
    #[cfg(not(windows))]
    {
        if replace {
            fs::rename(source, target)
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "immutable component user-data publication requires Windows",
            ))
        }
    }
}

fn atomic_replace_in_root_with_publish<G>(
    root: &Path,
    relative_path: &str,
    bytes: &[u8],
    before_commit: impl FnOnce() -> Result<G, &'static str>,
    publish: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), &'static str> {
    let segments = relative_segments(relative_path, false)?;
    let target = append_segments(root, &segments);
    let parent = target.parent().ok_or("component.user_data_path_invalid")?;
    ensure_relative_directories(root, &segments[..segments.len() - 1])?;
    match fs::symlink_metadata(&target) {
        Ok(metadata) if activation_unsafe_entry(&metadata) || !metadata.is_file() => {
            return Err("component.user_data_path_unsafe");
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("component.user_data_write_failed"),
    }
    let write_id = NEXT_WRITE_ID.fetch_add(1, Ordering::Relaxed);
    let nonce = ipc::random_hex(16).map_err(|_| "component.user_data_write_failed")?;
    let temporary = parent.join(format!(
        "__yichen_write_{}_{}_{}.tmp",
        std::process::id(),
        write_id,
        nonce,
    ));
    let mut temporary_created = false;
    let mut publication_attempted = false;
    let write_result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|_| "component.user_data_write_failed")?;
        temporary_created = true;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| "component.user_data_write_failed")?;
        drop(file);
        let _commit = before_commit()?;
        publication_attempted = true;
        publish(&temporary, &target).map_err(|_| "component.user_data_write_outcome_unknown")?;
        Ok(())
    })();
    // An attempted publication can have taken effect despite an OS error.
    // Preserve its remaining bytes for the original caller's readback.
    if temporary_created && !publication_attempted {
        let _ = fs::remove_file(&temporary);
    }
    write_result
}

fn delete_from_root(root: Option<&Path>, relative_path: &str) -> Result<(), &'static str> {
    let Some(root) = root else {
        return Ok(());
    };
    let target = existing_relative_target(root, relative_path, false)?;
    let metadata = match fs::symlink_metadata(&target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err("component.user_data_delete_failed"),
    };
    if activation_unsafe_entry(&metadata) {
        return Err("component.user_data_path_unsafe");
    }
    if metadata.is_file() {
        return fs::remove_file(target).map_err(|_| "component.user_data_delete_failed");
    }
    if !metadata.is_dir() {
        return Err("component.user_data_path_unsafe");
    }
    ensure_tree_has_no_links(&target)?;
    fs::remove_dir_all(target).map_err(|_| "component.user_data_delete_failed")
}

#[tauri::command]
pub(crate) fn component_user_data_list(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    user_data: State<'_, DesktopComponentUserDataState>,
    request: CommandEnvelope<ComponentUserDataPathRequest>,
) -> Result<CommandResponseEnvelope<ComponentUserDataListResult>, &'static str> {
    validate_request(&request, COMPONENT_USER_DATA_LIST_COMMAND)?;
    let person_id = authenticated_person_id(&identity)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let result = components.with_authorized_standard_tool_scope(
        &request.payload.component_id,
        &request.payload.instance_id,
        &person_id,
        COMPONENT_USER_DATA_PACKAGE_ID,
        &["user_data.list"],
        || match native_member_scope(
            &person_id,
            &request.payload.component_id,
            request.payload.member_projection.as_ref(),
        )? {
            Some(scope) => user_data.list_member(&scope, &request.payload.relative_path),
            None => user_data.list(
                &person_id,
                &request.payload.component_id,
                &request.payload.relative_path,
            ),
        },
    )?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn component_user_data_read(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    user_data: State<'_, DesktopComponentUserDataState>,
    request: CommandEnvelope<ComponentUserDataPathRequest>,
) -> Result<CommandResponseEnvelope<ComponentUserDataReadResult>, &'static str> {
    validate_request(&request, COMPONENT_USER_DATA_READ_COMMAND)?;
    let person_id = authenticated_person_id(&identity)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let result = components.with_authorized_standard_tool_scope(
        &request.payload.component_id,
        &request.payload.instance_id,
        &person_id,
        COMPONENT_USER_DATA_PACKAGE_ID,
        &["user_data.read"],
        || match native_member_scope(
            &person_id,
            &request.payload.component_id,
            request.payload.member_projection.as_ref(),
        )? {
            Some(scope) => user_data.read_member(&scope, &request.payload.relative_path),
            None => user_data.read(
                &person_id,
                &request.payload.component_id,
                &request.payload.relative_path,
            ),
        },
    )?;
    CommandResponseEnvelope::succeeded(response_trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn component_user_data_atomic_replace(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    user_data: State<'_, DesktopComponentUserDataState>,
    request: CommandEnvelope<ComponentUserDataWriteRequest>,
) -> Result<CommandResponseEnvelope<ComponentUserDataMutationResult>, &'static str> {
    validate_request(&request, COMPONENT_USER_DATA_ATOMIC_REPLACE_COMMAND)?;
    let person_id = authenticated_person_id(&identity)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    components.with_authorized_standard_tool_scope(
        &request.payload.component_id,
        &request.payload.instance_id,
        &person_id,
        COMPONENT_USER_DATA_PACKAGE_ID,
        &["user_data.atomic_replace"],
        || match native_member_scope(
            &person_id,
            &request.payload.component_id,
            request.payload.member_projection.as_ref(),
        )? {
            Some(scope) => user_data.atomic_replace_member(
                &scope,
                &request.payload.relative_path,
                &request.payload.bytes,
            ),
            None => user_data.atomic_replace(
                &person_id,
                &request.payload.component_id,
                &request.payload.relative_path,
                &request.payload.bytes,
            ),
        },
    )?;
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        ComponentUserDataMutationResult { applied: true },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn component_user_data_delete(
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    user_data: State<'_, DesktopComponentUserDataState>,
    request: CommandEnvelope<ComponentUserDataPathRequest>,
) -> Result<CommandResponseEnvelope<ComponentUserDataMutationResult>, &'static str> {
    validate_request(&request, COMPONENT_USER_DATA_DELETE_COMMAND)?;
    let person_id = authenticated_person_id(&identity)?;
    let response_trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    components.with_authorized_standard_tool_scope(
        &request.payload.component_id,
        &request.payload.instance_id,
        &person_id,
        COMPONENT_USER_DATA_PACKAGE_ID,
        &["user_data.delete"],
        || match native_member_scope(
            &person_id,
            &request.payload.component_id,
            request.payload.member_projection.as_ref(),
        )? {
            Some(scope) => user_data.delete_member(&scope, &request.payload.relative_path),
            None => user_data.delete(
                &person_id,
                &request.payload.component_id,
                &request.payload.relative_path,
            ),
        },
    )?;
    CommandResponseEnvelope::succeeded(
        response_trace,
        request.command_id,
        ComponentUserDataMutationResult { applied: true },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

fn native_member_scope(
    host_person_id: &str,
    component_id: &str,
    selector: Option<&NativeMemberComponentProjectionSelector>,
) -> Result<Option<MemberComponentDataScope>, &'static str> {
    selector
        .map(|selector| {
            if selector.object.is_some() {
                return Err("component.member_data_scope_invalid");
            }
            MemberComponentDataScope::from_native_projection(host_person_id, selector, component_id)
        })
        .transpose()
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<(), &'static str>
where
    T: ComponentUserDataRequest,
{
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    if request.payload.contract_version() != COMPONENT_USER_DATA_CONTRACT_VERSION {
        return Err("component.user_data_contract_unsupported");
    }
    Ok(())
}

trait ComponentUserDataRequest {
    fn contract_version(&self) -> u16;
}

impl ComponentUserDataRequest for ComponentUserDataPathRequest {
    fn contract_version(&self) -> u16 {
        self.contract_version
    }
}

impl ComponentUserDataRequest for ComponentUserDataWriteRequest {
    fn contract_version(&self) -> u16 {
        self.contract_version
    }
}

fn authenticated_person_id(identity: &DesktopIdentityState) -> Result<String, &'static str> {
    identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")
}

fn validate_person_id(person_id: &str) -> Result<(), &'static str> {
    if person_id.len() == 64
        && person_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err("component.user_data_scope_invalid")
    }
}

fn validate_component_id(component_id: &str) -> Result<(), &'static str> {
    if component_id.len() > 128
        || component_id.split('.').count() < 2
        || component_id.split('.').any(|segment| {
            segment.is_empty()
                || !segment.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'_' | b'-')
                })
        })
    {
        return Err("component.user_data_scope_invalid");
    }
    Ok(())
}

fn existing_relative_target(
    root: &Path,
    relative_path: &str,
    allow_empty: bool,
) -> Result<PathBuf, &'static str> {
    let segments = relative_segments(relative_path, allow_empty)?;
    let mut target = root.to_path_buf();
    for (index, segment) in segments.iter().enumerate() {
        target.push(segment);
        if index + 1 == segments.len() {
            break;
        }
        match fs::symlink_metadata(&target) {
            Ok(metadata) if !activation_unsafe_entry(&metadata) && metadata.is_dir() => {}
            Ok(_) => return Err("component.user_data_path_unsafe"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => return Err("component.user_data_read_failed"),
        }
    }
    Ok(target)
}

fn append_segments(root: &Path, segments: &[&str]) -> PathBuf {
    let mut target = root.to_path_buf();
    for segment in segments {
        target.push(segment);
    }
    target
}

fn relative_segments(relative_path: &str, allow_empty: bool) -> Result<Vec<&str>, &'static str> {
    if relative_path.is_empty() {
        return allow_empty
            .then(Vec::new)
            .ok_or("component.user_data_path_invalid");
    }
    if relative_path.len() > 1_024 || relative_path.contains('\\') {
        return Err("component.user_data_path_invalid");
    }
    let segments = relative_path.split('/').collect::<Vec<_>>();
    if segments.len() > 16 || segments.iter().any(|segment| !valid_path_segment(segment)) {
        return Err("component.user_data_path_invalid");
    }
    Ok(segments)
}

fn valid_path_segment(segment: &str) -> bool {
    if segment.is_empty()
        || segment.len() > 128
        || segment == "."
        || segment == ".."
        || segment.ends_with('.')
        || !segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return false;
    }
    let stem = segment.split('.').next().unwrap_or_default();
    let upper = stem.to_ascii_uppercase();
    !matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && matches!(upper.as_bytes()[3], b'1'..=b'9'))
}

fn plain_directory_exists(path: &Path) -> Result<bool, &'static str> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !activation_unsafe_entry(&metadata) && metadata.is_dir() => Ok(true),
        Ok(_) => Err("component.user_data_path_unsafe"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err("component.user_data_read_failed"),
    }
}

fn ensure_plain_directory(path: &Path) -> Result<(), &'static str> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !activation_unsafe_entry(&metadata) && metadata.is_dir() => Ok(()),
        Ok(_) => Err("component.user_data_path_unsafe"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|_| "component.user_data_write_failed")
        }
        Err(_) => Err("component.user_data_write_failed"),
    }
}

fn ensure_relative_directories(root: &Path, segments: &[&str]) -> Result<(), &'static str> {
    let mut current = root.to_path_buf();
    for segment in segments {
        current.push(segment);
        ensure_plain_directory(&current)?;
    }
    Ok(())
}

fn ensure_tree_has_no_links(path: &Path) -> Result<(), &'static str> {
    for entry in fs::read_dir(path).map_err(|_| "component.user_data_delete_failed")? {
        let entry = entry.map_err(|_| "component.user_data_delete_failed")?;
        let metadata =
            fs::symlink_metadata(entry.path()).map_err(|_| "component.user_data_delete_failed")?;
        if activation_unsafe_entry(&metadata) {
            return Err("component.user_data_path_unsafe");
        }
        if metadata.is_dir() {
            ensure_tree_has_no_links(&entry.path())?;
        } else if !metadata.is_file() {
            return Err("component.user_data_path_unsafe");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (PathBuf, DesktopComponentUserDataState, String) {
        let root = std::env::temp_dir().join(format!(
            "yichen-component-user-data-{}-{}",
            std::process::id(),
            NEXT_WRITE_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("fixture root");
        let state = DesktopComponentUserDataState::new(root.clone()).expect("state");
        (root, state, "a".repeat(64))
    }

    #[test]
    fn rejects_absolute_and_traversal_paths() {
        for path in [
            "../entry.json",
            "/entry.json",
            "book\\entry.json",
            "CON.json",
        ] {
            assert!(relative_segments(path, false).is_err(), "accepted {path}");
        }
    }

    #[test]
    fn writes_reads_lists_and_deletes_component_scoped_files() {
        let (root, state, person_id) = fixture();
        state
            .atomic_replace(
                &person_id,
                "yichen.entry_wordbook",
                "books/book-1/entries/entry-1.json",
                br#"{"field":"value"}"#,
            )
            .expect("write");
        let read = state
            .read(
                &person_id,
                "yichen.entry_wordbook",
                "books/book-1/entries/entry-1.json",
            )
            .expect("read");
        assert_eq!(
            read.bytes.as_deref(),
            Some(br#"{"field":"value"}"#.as_slice())
        );
        let list = state
            .list(&person_id, "yichen.entry_wordbook", "books/book-1/entries")
            .expect("list");
        assert_eq!(list.entries.len(), 1);
        assert!(state
            .read(&"b".repeat(64), "yichen.entry_wordbook", "books/book-1/entries/entry-1.json")
            .expect("separate person lookup")
            .bytes
            .is_none());
        state
            .delete(&person_id, "yichen.entry_wordbook", "books/book-1")
            .expect("delete");
        assert!(
            state
                .read(
                    &person_id,
                    "yichen.entry_wordbook",
                    "books/book-1/entries/entry-1.json",
                )
                .expect("missing read")
                .bytes
                .is_none()
        );
        fs::remove_dir_all(root).expect("cleanup");
    }
}
