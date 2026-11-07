use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;

use serde::{Deserialize, Serialize};
use yichen_contracts::{
    PersonalWorkspaceDescriptor, ServerMemberCard, WorkspaceCachedRole,
    WorkspaceConnectionDiagnostic, WorkspaceConnectionDiagnosticKind, WorkspaceEntryKind,
    WorkspaceInvitation,
};
use yichen_identity::IdentityLocalProfile;
use yichen_interconnect::decode_invitation_code;
use yichen_server::verify_member_card;

use crate::personal_identity_link::{
    personal_link_record, verified_personal_link_connection_record, verify_personal_link_record,
};

const STORE_SCHEMA_VERSION: u16 = 2;
const STORE_DIRECTORY: &str = "interconnect";
const STORE_LOCK_FILE: &str = ".workspaces.lock";
const STORE_SLOT_A: &str = "workspaces-a.json";
const STORE_SLOT_B: &str = "workspaces-b.json";
const MAX_STORE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CONNECTIONS: usize = 128;
const MAX_INVITATION_BYTES: usize = 256 * 1024;

static STORE_MUTEX: Mutex<()> = Mutex::new(());

#[path = "workspace_connections/file_window_closes.rs"]
mod file_window_closes;
pub(crate) use file_window_closes::PendingFileWindowClose;

#[path = "workspace_connections/target_locators.rs"]
mod target_locators;
pub(crate) use target_locators::{
    LocatorAccountSelector, ResolvedTargetLocator, TargetLocatorSelectionKind,
    VerifiedLocatorTarget,
};

#[cfg(windows)]
const DELETE_ACCESS: u32 = 0x0001_0000;
#[cfg(windows)]
const GENERIC_READ: u32 = 0x8000_0000;
#[cfg(windows)]
const GENERIC_WRITE: u32 = 0x4000_0000;
#[cfg(windows)]
const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnownWorkspaceConnection {
    pub workspace_id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_description: Option<String>,
    pub kind: WorkspaceEntryKind,
    pub invitation_code: String,
    pub server_id: Option<String>,
    pub device_id: Option<String>,
    pub application_id: Option<String>,
    pub member_card: Option<ServerMemberCard>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_workspace_descriptor: Option<PersonalWorkspaceDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_link_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_role: Option<WorkspaceCachedRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_role_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_role_display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_role_at_unix_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_diagnostic: Option<WorkspaceConnectionDiagnostic>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceConnectionStoreWire {
    schema_version: u16,
    owner_person_id: String,
    generation: u64,
    connections: Vec<KnownWorkspaceConnection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_file_window_closes: Vec<PendingFileWindowClose>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    target_locators: Vec<target_locators::TargetLocatorRecord>,
}

pub struct WorkspaceConnectionStore;

impl WorkspaceConnectionStore {
    pub fn load(
        profile: &IdentityLocalProfile,
    ) -> Result<Vec<KnownWorkspaceConnection>, &'static str> {
        let mut connections = with_store_lock(profile, load_unlocked)?;
        let now = crate::ipc::unix_time_ms()?.max(1);
        project_linked_connection_diagnostics(&mut connections, now, |connection| {
            let link_id = connection
                .personal_link_id
                .as_deref()
                .ok_or("workspace.connection_store_invalid")?;
            let descriptor = connection
                .personal_workspace_descriptor
                .as_ref()
                .ok_or("workspace.connection_store_invalid")?;
            // The persisted owner and peer binding remain mandatory, independently
            // of whether this previously joined link can authenticate today.
            let record = personal_link_record(profile, link_id)?
                .ok_or("workspace.connection_store_invalid")?;
            if record.local.person_id != profile.person_id().as_str()
                || record.peer.workspace_id != connection.workspace_id
                || Some(record.peer.device_id.as_str()) != connection.device_id.as_deref()
                || record.peer_workspace_descriptor() != descriptor
            {
                return Err("workspace.connection_store_invalid");
            }
            verify_personal_link_record(&record, descriptor, now).map(|_| ())
        })?;
        Ok(connections)
    }

    pub fn upsert(
        profile: &IdentityLocalProfile,
        mut connection: KnownWorkspaceConnection,
    ) -> Result<(), &'static str> {
        validate_linked_connection_proofs(profile, std::slice::from_ref(&connection))?;
        with_store_lock(profile, |directory, owner| {
            let mut connections = load_unlocked(directory, owner)?;
            if connection.kind == WorkspaceEntryKind::TrustedDevice
                && connection.personal_workspace_descriptor.is_none()
                && let Some(existing) = connections
                    .iter()
                    .find(|existing| existing.workspace_id == connection.workspace_id)
            {
                connection.personal_workspace_descriptor =
                    existing.personal_workspace_descriptor.clone();
            }
            connections.retain(|existing| existing.workspace_id != connection.workspace_id);
            connections.push(connection);
            save_unlocked(directory, owner, connections)
        })
    }

    /// Late authenticated refreshes may replace an existing binding, but must
    /// never recreate a forgotten connection or overwrite a newer refresh.
    pub(crate) fn replace_if_current(
        profile: &IdentityLocalProfile,
        expected: &KnownWorkspaceConnection,
        connection: KnownWorkspaceConnection,
    ) -> Result<(), &'static str> {
        Self::upsert_if_current(profile, Some(expected), connection)
    }

    pub(crate) fn upsert_if_current(
        profile: &IdentityLocalProfile,
        expected: Option<&KnownWorkspaceConnection>,
        connection: KnownWorkspaceConnection,
    ) -> Result<(), &'static str> {
        if expected.is_some_and(|expected| {
            connection.workspace_id != expected.workspace_id || connection.kind != expected.kind
        }) {
            return Err("remote.request_context_changed");
        }
        validate_linked_connection_proofs(profile, std::slice::from_ref(&connection))?;
        with_store_lock(profile, |directory, owner| {
            let mut connections = load_unlocked(directory, owner)?;
            let current = connections
                .iter()
                .find(|current| current.workspace_id == connection.workspace_id);
            if current == Some(&connection) {
                return Ok(());
            }
            if current != expected {
                return Err("remote.request_context_changed");
            }
            connections.retain(|current| current.workspace_id != connection.workspace_id);
            connections.push(connection);
            save_unlocked(directory, owner, connections)
        })
    }

    pub fn replace_trusted_devices(
        profile: &IdentityLocalProfile,
        mut trusted_devices: Vec<KnownWorkspaceConnection>,
    ) -> Result<(), &'static str> {
        with_store_lock(profile, |directory, owner| {
            let existing = load_unlocked(directory, owner)?;
            let previous = existing
                .iter()
                .filter(|connection| connection.kind == WorkspaceEntryKind::TrustedDevice)
                .map(|connection| (connection.workspace_id.as_str(), connection))
                .collect::<std::collections::BTreeMap<_, _>>();
            for connection in &mut trusted_devices {
                if let Some(prior) = previous.get(connection.workspace_id.as_str()) {
                    connection.local_alias = prior.local_alias.clone();
                    if connection.personal_workspace_descriptor.is_none()
                        && connection.invitation_code.is_empty()
                        && !prior.invitation_code.is_empty()
                    {
                        connection.invitation_code = prior.invitation_code.clone();
                    }
                }
            }
            let incoming_ids = trusted_devices
                .iter()
                .map(|connection| connection.workspace_id.clone())
                .collect::<std::collections::BTreeSet<_>>();
            let mut connections = existing
                .into_iter()
                .filter(|connection| {
                    connection.kind != WorkspaceEntryKind::TrustedDevice
                        || connection.personal_link_id.is_some()
                        || (connection.personal_workspace_descriptor.is_none()
                            && !incoming_ids.contains(&connection.workspace_id))
                })
                .collect::<Vec<_>>();
            connections.append(&mut trusted_devices);
            save_unlocked(directory, owner, connections)
        })
    }

    pub fn remove(
        profile: &IdentityLocalProfile,
        workspace_id: &str,
    ) -> Result<bool, &'static str> {
        with_store_lock(profile, |directory, owner| {
            let mut connections = load_unlocked(directory, owner)?;
            let initial_len = connections.len();
            connections.retain(|connection| connection.workspace_id != workspace_id);
            if connections.len() == initial_len {
                return Ok(false);
            }
            save_unlocked(directory, owner, connections)?;
            Ok(true)
        })
    }

    pub(crate) fn remove_if_current(
        profile: &IdentityLocalProfile,
        expected: &KnownWorkspaceConnection,
    ) -> Result<bool, &'static str> {
        with_store_lock(profile, |directory, owner| {
            let mut connections = load_unlocked(directory, owner)?;
            let current = connections
                .iter()
                .find(|current| current.workspace_id == expected.workspace_id);
            if current != Some(expected) {
                return Err("remote.request_context_changed");
            }
            connections.retain(|current| current.workspace_id != expected.workspace_id);
            save_unlocked(directory, owner, connections)?;
            Ok(true)
        })
    }

    pub fn set_local_alias(
        profile: &IdentityLocalProfile,
        workspace_id: &str,
        local_alias: Option<String>,
    ) -> Result<bool, &'static str> {
        with_store_lock(profile, |directory, owner| {
            let mut connections = load_unlocked(directory, owner)?;
            let Some(connection) = connections
                .iter_mut()
                .find(|connection| connection.workspace_id == workspace_id)
            else {
                return Ok(false);
            };
            connection.local_alias = local_alias;
            save_unlocked(directory, owner, connections)?;
            Ok(true)
        })
    }

    pub fn record_diagnostic(
        profile: &IdentityLocalProfile,
        workspace_id: &str,
        diagnostic: WorkspaceConnectionDiagnostic,
    ) -> Result<bool, &'static str> {
        with_store_lock(profile, |directory, owner| {
            let mut connections = load_unlocked(directory, owner)?;
            let Some(connection) = connections
                .iter_mut()
                .find(|connection| connection.workspace_id == workspace_id)
            else {
                return Ok(false);
            };
            connection.last_diagnostic = Some(diagnostic);
            save_unlocked(directory, owner, connections)?;
            Ok(true)
        })
    }
}

fn project_linked_connection_diagnostics(
    connections: &mut [KnownWorkspaceConnection],
    now: u64,
    mut verify: impl FnMut(&KnownWorkspaceConnection) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    for connection in connections {
        if connection
            .public_description
            .as_deref()
            .is_some_and(|description| {
                description.trim().is_empty()
                    || description.chars().count() > 512
                    || description.chars().any(char::is_control)
            })
        {
            return Err("workspace.connection_store_invalid");
        }
        if connection.personal_link_id.is_none()
            || connection.personal_workspace_descriptor.is_none()
        {
            continue;
        }
        if let Err(code) = verify(connection) {
            match code {
                "personal.link_not_ready"
                | "personal.link_credential_pair_rejected"
                | "personal.link_peer_descriptor_invalid"
                | "personal.link_local_receipt_invalid"
                | "personal.link_peer_receipt_rejected" => {
                    connection.last_diagnostic = Some(WorkspaceConnectionDiagnostic {
                        kind: WorkspaceConnectionDiagnosticKind::AuthenticationRejected,
                        code: code.to_owned(),
                        retryable: false,
                        occurred_at_unix_ms: now,
                    });
                }
                _ => return Err(code),
            }
        }
    }
    Ok(())
}

fn validate_linked_connection_proofs(
    profile: &IdentityLocalProfile,
    connections: &[KnownWorkspaceConnection],
) -> Result<(), &'static str> {
    let now = crate::ipc::unix_time_ms()?.max(1);
    for connection in connections {
        let (Some(link_id), Some(descriptor)) = (
            connection.personal_link_id.as_deref(),
            connection.personal_workspace_descriptor.as_ref(),
        ) else {
            continue;
        };
        let record = verified_personal_link_connection_record(profile, link_id, descriptor, now)?;
        if record.peer.workspace_id != connection.workspace_id
            || Some(record.peer.device_id.as_str()) != connection.device_id.as_deref()
        {
            return Err("workspace.connection_store_invalid");
        }
    }
    Ok(())
}

enum SlotState {
    Missing,
    Valid(WorkspaceConnectionStoreWire),
    Invalid(&'static str),
    UnsupportedVersion,
}

fn store_directory(profile: &IdentityLocalProfile) -> Result<PathBuf, &'static str> {
    let directory = profile.paths().identity_directory().join(STORE_DIRECTORY);
    if !directory.starts_with(profile.paths().identity_directory()) {
        return Err("workspace.connection_store_invalid");
    }
    Ok(directory)
}

fn with_store_lock<T>(
    profile: &IdentityLocalProfile,
    operation: impl FnOnce(&Path, &str) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let _guard = STORE_MUTEX
        .lock()
        .map_err(|_| "workspace.connection_store_unavailable")?;
    let directory = store_directory(profile)?;
    fs::create_dir_all(&directory).map_err(|_| "workspace.connection_store_unavailable")?;
    let directory = directory
        .canonicalize()
        .map_err(|_| "workspace.connection_store_unavailable")?;
    if !directory.starts_with(profile.paths().identity_directory()) {
        return Err("workspace.connection_store_invalid");
    }
    let _process_lock = acquire_process_lock(&directory)?;
    operation(&directory, profile.person_id().as_str())
}

#[cfg(windows)]
fn acquire_process_lock(directory: &Path) -> Result<File, &'static str> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE_ACCESS)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(directory.join(STORE_LOCK_FILE))
        .map_err(|_| "workspace.connection_store_busy")
}

#[cfg(not(windows))]
struct ProcessFileLock {
    _file: File,
    path: PathBuf,
}

#[cfg(not(windows))]
impl Drop for ProcessFileLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(not(windows))]
fn acquire_process_lock(directory: &Path) -> Result<ProcessFileLock, &'static str> {
    let path = directory.join(STORE_LOCK_FILE);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|_| "workspace.connection_store_busy")?;
    Ok(ProcessFileLock { _file: file, path })
}

fn load_unlocked(
    directory: &Path,
    expected_owner: &str,
) -> Result<Vec<KnownWorkspaceConnection>, &'static str> {
    let a = read_slot(&directory.join(STORE_SLOT_A), expected_owner);
    let b = read_slot(&directory.join(STORE_SLOT_B), expected_owner);
    let mut connections = select_current(&a, &b)?
        .map(|wire| wire.connections.clone())
        .unwrap_or_default();
    normalize_connections(&mut connections);
    Ok(connections)
}

fn save_unlocked(
    directory: &Path,
    expected_owner: &str,
    connections: Vec<KnownWorkspaceConnection>,
) -> Result<(), &'static str> {
    save_with_file_closes_unlocked(directory, expected_owner, connections, None)
}

fn save_with_file_closes_unlocked(
    directory: &Path,
    expected_owner: &str,
    connections: Vec<KnownWorkspaceConnection>,
    pending: Option<Vec<PendingFileWindowClose>>,
) -> Result<(), &'static str> {
    save_store_unlocked(directory, expected_owner, connections, pending, None)
}

fn save_store_unlocked(
    directory: &Path,
    expected_owner: &str,
    mut connections: Vec<KnownWorkspaceConnection>,
    pending: Option<Vec<PendingFileWindowClose>>,
    locators: Option<Vec<target_locators::TargetLocatorRecord>>,
) -> Result<(), &'static str> {
    if connections.len() > MAX_CONNECTIONS {
        return Err("workspace.connection_store_too_large");
    }
    normalize_connections(&mut connections);
    connections.sort_by(|left, right| left.workspace_id.cmp(&right.workspace_id));
    validate_connections(&connections, expected_owner)?;
    let a_path = directory.join(STORE_SLOT_A);
    let b_path = directory.join(STORE_SLOT_B);
    let a = read_slot(&a_path, expected_owner);
    let b = read_slot(&b_path, expected_owner);
    let current = select_current(&a, &b)?;
    let mut pending_file_window_closes = pending.unwrap_or_else(|| current.map(|wire| wire.pending_file_window_closes.clone()).unwrap_or_default());
    pending_file_window_closes.retain(|close| connections.iter().any(|connection| close.matches_connection(connection)));
    file_window_closes::validate_pending(&pending_file_window_closes)?;
    let next_generation = match current {
        Some(wire) => wire
            .generation
            .checked_add(1)
            .ok_or("workspace.connection_store_generation_exhausted")?,
        None => 1,
    };
    let mut target_locators = locators.unwrap_or_else(|| current
        .map(|wire| wire.target_locators.clone()).unwrap_or_default());
    target_locators.sort_by(|left, right| left.key.cmp(&right.key));
    target_locators::validate_records(&target_locators, expected_owner, next_generation)?;
    let target = match (&a, &b) {
        (SlotState::Valid(a), SlotState::Valid(b)) => {
            if a.generation <= b.generation {
                &a_path
            } else {
                &b_path
            }
        }
        (SlotState::Valid(_), _) => &b_path,
        (_, SlotState::Valid(_)) => &a_path,
        (SlotState::Missing, SlotState::Missing) => &a_path,
        _ => return Err(slot_failure(&a, &b)),
    };
    let bytes = serde_json::to_vec(&WorkspaceConnectionStoreWire {
        schema_version: STORE_SCHEMA_VERSION,
        owner_person_id: expected_owner.to_owned(),
        generation: next_generation,
        connections,
        pending_file_window_closes,
        target_locators,
    })
    .map_err(|_| "workspace.connection_store_invalid")?;
    if bytes.len() > usize::try_from(MAX_STORE_BYTES).unwrap_or(usize::MAX) {
        return Err("workspace.connection_store_too_large");
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(target)
        .map_err(|_| "workspace.connection_store_unavailable")?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| "workspace.connection_store_unavailable")
}

fn normalize_connections(connections: &mut [KnownWorkspaceConnection]) {
    for connection in connections {
        if connection.kind == WorkspaceEntryKind::TrustedDevice
            && connection.personal_workspace_descriptor.is_some()
        {
            connection.invitation_code.clear();
        }
    }
}

fn select_current<'a>(
    a: &'a SlotState,
    b: &'a SlotState,
) -> Result<Option<&'a WorkspaceConnectionStoreWire>, &'static str> {
    // A newer writer may have deliberately replaced or cleared an address.
    // Never treat an unknown version as corruption and silently use old LAN data.
    if matches!(a, SlotState::UnsupportedVersion) || matches!(b, SlotState::UnsupportedVersion) {
        return Err("workspace.connection_store_version_unsupported");
    }
    match (a, b) {
        (SlotState::Valid(a), SlotState::Valid(b)) => {
            Ok(Some(if a.generation >= b.generation { a } else { b }))
        }
        (SlotState::Valid(value), _) | (_, SlotState::Valid(value)) => Ok(Some(value)),
        (SlotState::Missing, SlotState::Missing) => Ok(None),
        _ => Err(slot_failure(a, b)),
    }
}

fn slot_failure(a: &SlotState, b: &SlotState) -> &'static str {
    for state in [a, b] {
        if let SlotState::Invalid(error) = state {
            if *error == "workspace.connection_store_unavailable" {
                return error;
            }
        }
    }
    "workspace.connection_store_invalid"
}

fn read_slot(path: &Path, expected_owner: &str) -> SlotState {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return SlotState::Missing,
        Err(_) => return SlotState::Invalid("workspace.connection_store_unavailable"),
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() == 0
        || metadata.len() > MAX_STORE_BYTES
    {
        return SlotState::Invalid("workspace.connection_store_invalid");
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return SlotState::Invalid("workspace.connection_store_unavailable"),
    };
    #[derive(Deserialize)]
    struct StoreVersion {
        schema_version: u16,
    }
    match serde_json::from_slice::<StoreVersion>(&bytes) {
        Ok(version) if version.schema_version > STORE_SCHEMA_VERSION => {
            return SlotState::UnsupportedVersion;
        }
        Ok(version) if matches!(version.schema_version, 1 | STORE_SCHEMA_VERSION) => {}
        _ => return SlotState::Invalid("workspace.connection_store_invalid"),
    }
    let wire = match serde_json::from_slice::<WorkspaceConnectionStoreWire>(&bytes) {
        Ok(wire) => wire,
        Err(_) => return SlotState::Invalid("workspace.connection_store_invalid"),
    };
    if wire.owner_person_id != expected_owner
        || wire.generation == 0
        || wire.connections.len() > MAX_CONNECTIONS
        || (wire.schema_version == 1 && !wire.target_locators.is_empty())
    {
        return SlotState::Invalid("workspace.connection_store_invalid");
    }
    if validate_connections(&wire.connections, expected_owner).is_err()
        || file_window_closes::validate_pending(&wire.pending_file_window_closes).is_err()
        || target_locators::validate_records(&wire.target_locators, expected_owner, wire.generation).is_err() {
        return SlotState::Invalid("workspace.connection_store_invalid");
    }
    SlotState::Valid(wire)
}

fn validate_connections(
    connections: &[KnownWorkspaceConnection],
    expected_owner: &str,
) -> Result<(), &'static str> {
    let mut previous = None;
    for connection in connections {
        if connection.kind == WorkspaceEntryKind::LocalPersonal
            || connection.workspace_id.is_empty()
            || connection.workspace_id.len() > 128
            || connection.display_name.is_empty()
            || connection.display_name.chars().count() > 128
            || connection.display_name.chars().any(char::is_control)
            || connection.invitation_code.len() > MAX_INVITATION_BYTES
        {
            return Err("workspace.connection_store_invalid");
        }
        if connection.local_alias.as_deref().is_some_and(|alias| {
            alias.is_empty() || alias.chars().count() > 128 || alias.chars().any(char::is_control)
        }) || connection.cached_role_id.as_deref().is_some_and(|role_id| {
            role_id.is_empty()
                || role_id.len() > 64
                || !role_id.is_ascii()
                || !role_id
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        }) || connection
            .cached_role_display_name
            .as_deref()
            .is_some_and(|display_name| {
                display_name.is_empty()
                    || display_name.chars().count() > 128
                    || display_name.chars().any(char::is_control)
            })
            || connection.cached_role.is_some() && connection.cached_role_at_unix_ms.is_none()
            || connection.cached_role_id.is_some() != connection.cached_role_display_name.is_some()
            || connection.cached_role_id.is_some() && connection.cached_role_at_unix_ms.is_none()
            || connection.cached_role_at_unix_ms.is_some()
                && connection.cached_role.is_none()
                && connection.cached_role_id.is_none()
            || connection.cached_role_at_unix_ms == Some(0)
            || connection
                .last_diagnostic
                .as_ref()
                .is_some_and(|diagnostic| diagnostic.validate().is_err())
        {
            return Err("workspace.connection_store_invalid");
        }
        if previous.is_some_and(|value: &String| value >= &connection.workspace_id) {
            return Err("workspace.connection_store_invalid");
        }
        if connection
            .application_id
            .as_deref()
            .is_some_and(|value| !is_lower_hex(value, 32))
        {
            return Err("workspace.connection_store_invalid");
        }
        if connection
            .personal_link_id
            .as_deref()
            .is_some_and(|value| !is_lower_hex(value, 64))
        {
            return Err("workspace.connection_store_invalid");
        }
        match connection.kind {
            WorkspaceEntryKind::Server => {
                if connection.personal_workspace_descriptor.is_some()
                    || connection.personal_link_id.is_some()
                    || connection.invitation_code.is_empty()
                {
                    return Err("workspace.connection_store_invalid");
                }
                let WorkspaceInvitation::Server { server_license } =
                    decode_invitation_code(&connection.invitation_code)
                        .map_err(|_| "workspace.connection_store_invalid")?
                else {
                    return Err("workspace.connection_store_invalid");
                };
                if connection.workspace_id != server_license.claims.workspace_id
                    || connection.server_id.as_deref()
                        != Some(server_license.claims.server_id.as_str())
                    || connection.device_id.is_some()
                {
                    return Err("workspace.connection_store_invalid");
                }
                if let Some(card) = &connection.member_card {
                    if card.claims.person_id != expected_owner
                        || card.claims.workspace_id != connection.workspace_id
                        || card.claims.server_id != server_license.claims.server_id
                    {
                        return Err("workspace.connection_store_invalid");
                    }
                    verify_member_card(card, &server_license.claims.server_public_key)
                        .map_err(|_| "workspace.connection_store_invalid")?;
                }
            }
            WorkspaceEntryKind::TrustedDevice => {
                if let Some(descriptor) = &connection.personal_workspace_descriptor {
                    descriptor
                        .validate()
                        .map_err(|_| "workspace.connection_store_invalid")?;
                    // Legacy same-root slots may retain an invitation that load normalizes away.
                    if descriptor.claims.workspace_id != connection.workspace_id
                        || Some(descriptor.claims.owner_device_id.as_str())
                            != connection.device_id.as_deref()
                        || (connection.personal_link_id.is_none()
                            && descriptor.claims.person_id != expected_owner)
                        || (connection.personal_link_id.is_some()
                            && !connection.invitation_code.is_empty())
                    {
                        return Err("workspace.connection_store_invalid");
                    }
                } else {
                    if connection.invitation_code.is_empty() {
                        return Err("workspace.connection_store_invalid");
                    }
                    match decode_invitation_code(&connection.invitation_code)
                        .map_err(|_| "workspace.connection_store_invalid")?
                    {
                        WorkspaceInvitation::TrustedDevice { invitation } => {
                            if connection.personal_link_id.is_some()
                                || connection.workspace_id != invitation.claims.workspace_id
                                || connection.device_id.as_deref()
                                    != Some(invitation.claims.host_device_id.as_str())
                                || invitation.claims.host_person_id != expected_owner
                            {
                                return Err("workspace.connection_store_invalid");
                            }
                        }
                        WorkspaceInvitation::PersonalDeviceLink { invitation } => {
                            if connection.personal_link_id.as_deref()
                                != Some(invitation.public.claims.link_id.as_str())
                                || connection.workspace_id
                                    != invitation.public.claims.host_workspace_id
                                || connection.device_id.as_deref()
                                    != Some(invitation.public.claims.host_device_id.as_str())
                            {
                                return Err("workspace.connection_store_invalid");
                            }
                        }
                        WorkspaceInvitation::Server { .. } => {
                            return Err("workspace.connection_store_invalid");
                        }
                    }
                }
                if connection.server_id.is_some() || connection.member_card.is_some() {
                    return Err("workspace.connection_store_invalid");
                }
            }
            WorkspaceEntryKind::LocalPersonal => {
                return Err("workspace.connection_store_invalid");
            }
        }
        previous = Some(&connection.workspace_id);
    }
    Ok(())
}

fn is_lower_hex(value: &str, expected_length: usize) -> bool {
    value.len() == expected_length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && !value.bytes().all(|byte| byte == b'0')
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Barrier, Mutex};
    use std::thread;

    use yichen_contracts::{
        PERSONAL_DEVICE_TRUST_SCHEMA_VERSION, PersonalWorkspaceDescriptor,
        PersonalWorkspaceDescriptorClaims, SERVER_LICENSE_SCHEMA_VERSION,
        SERVER_MEMBER_CARD_DEFAULT_GROUP, SERVER_MEMBER_CARD_SCHEMA_VERSION,
        SERVER_REGISTRATION_PATH, ServerLicense, ServerLicenseClaims, ServerMemberCardClaims,
        ServerMemberDeviceClaim, ServerMemberRole, ServerMemberStatus,
    };
    use yichen_identity::{
        DeviceRegistrationService, DeviceType, FormalIdentityPackageService, IdentityCrypto,
        IdentityProfileService, KdfParameters, PersonId, ProtectedSecretRef, ProtectedSecretStore,
        ProtectedSecretStoreError, ProtectedSecretStoreErrorKind, RegisteredDevice, SecretBytes,
        SecretInput, SignatureDomain, SigningKeyHandle,
    };
    use yichen_interconnect::{
        create_trusted_device_invitation, encode_invitation_code, generate_tls_identity,
    };

    use super::*;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

    struct TestProfile {
        root: PathBuf,
        profile: IdentityLocalProfile,
    }

    impl TestProfile {
        fn new(person_seed: u64) -> Self {
            let root = std::env::temp_dir().join(format!(
                "yichen-workspace-connections-{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            let identities = root.join("identities");
            let workspaces = root.join("workspaces");
            fs::create_dir_all(&identities).expect("identities root");
            fs::create_dir_all(&workspaces).expect("workspaces root");
            let root = root.canonicalize().expect("canonical root");
            let person_id = PersonId::parse(format!("{person_seed:064x}")).expect("person id");
            let profile = IdentityProfileService::new()
                .open_or_create(&identities, &workspaces, &person_id)
                .expect("profile");
            Self { root, profile }
        }

        fn new_with_registered_device() -> (Self, RegisteredDevice) {
            let root = std::env::temp_dir().join(format!(
                "yichen-workspace-connections-{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            let identities = root.join("identities");
            let workspaces = root.join("workspaces");
            fs::create_dir_all(&identities).expect("identities root");
            fs::create_dir_all(&workspaces).expect("workspaces root");
            let root = root.canonicalize().expect("canonical root");
            let password = SecretInput::from_utf8("workspace connection test".to_owned())
                .expect("identity password");
            let package = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
                memory_kib: 19_456,
                iterations: 1,
                parallelism: 1,
            })
            .expect("identity package service");
            let mut creation = package
                .create_at_path(
                    &root.join("identity.yid"),
                    "workspace-connection-test",
                    "Workspace Connection Test",
                    &password,
                    1_000,
                )
                .expect("identity");
            creation.confirm_backup();
            let identity = creation.into_unlocked().expect("unlocked identity");
            let profile = IdentityProfileService::new()
                .open_or_create(&identities, &workspaces, identity.identity().person_id())
                .expect("profile");
            let secrets = MemorySecretStore::default();
            let device = DeviceRegistrationService::new(&secrets)
                .register_current_device(
                    &root.join("host.ydevice"),
                    &identity,
                    "Host desktop",
                    DeviceType::Desktop,
                    1_100,
                )
                .expect("host device");
            (Self { root, profile }, device)
        }

        fn store_directory(&self) -> PathBuf {
            store_directory(&self.profile).expect("store directory")
        }
    }

    impl Drop for TestProfile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[derive(Default)]
    struct MemorySecretStore {
        values: Mutex<BTreeMap<String, Vec<u8>>>,
    }

    impl ProtectedSecretStore for MemorySecretStore {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let mut values = self.values.lock().map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
            })?;
            if values.contains_key(reference.as_str()) {
                return Err(ProtectedSecretStoreError::new(
                    ProtectedSecretStoreErrorKind::AlreadyExists,
                ));
            }
            values.insert(reference.as_str().to_owned(), secret.expose().to_vec());
            Ok(())
        }

        fn load(
            &self,
            reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            let values = self.values.lock().map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
            })?;
            let bytes = values.get(reference.as_str()).ok_or_else(|| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
            })?;
            SecretBytes::from_bytes(bytes.clone()).map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
            })
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.values
                .lock()
                .map_err(|_| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
                })?
                .remove(reference.as_str())
                .map(|_| ())
                .ok_or_else(|| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
                })
        }
    }

    #[test]
    fn connection_shape_has_no_field_for_join_secrets() {
        let connection = KnownWorkspaceConnection {
            workspace_id: "workspace-01".into(),
            display_name: "Remote workspace".into(),
            kind: WorkspaceEntryKind::TrustedDevice,
            invitation_code: "yichen-invite-v1.example".into(),
            server_id: None,
            device_id: Some("device-01".into()),
            application_id: None,
            member_card: None,
            personal_workspace_descriptor: None,
            personal_link_id: None,
            local_alias: None,
            cached_role: None,
            cached_role_id: None,
            cached_role_display_name: None,
            public_description: None,
            cached_role_at_unix_ms: None,
            last_diagnostic: None,
        };
        let json = serde_json::to_string(&connection).expect("serialize");
        assert!(!json.contains("secret"));
        assert!(!json.contains("password"));
    }

    #[test]
    fn trusted_device_upsert_never_downgrades_a_signed_endpoint_descriptor() {
        let fixture = TestProfile::new(17);
        let workspace_id = "17".repeat(16);
        let device_id = "18".repeat(16);
        let descriptor = PersonalWorkspaceDescriptor {
            claims: PersonalWorkspaceDescriptorClaims {
                schema_version: PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
                descriptor_id: "19".repeat(32),
                person_id: fixture.profile.person_id().as_str().to_owned(),
                owner_device_id: device_id.clone(),
                owner_device_public_key: "1a".repeat(32),
                workspace_id: workspace_id.clone(),
                display_name: "Trusted workspace".to_owned(),
                tls_certificate_der_base64: "AQ".to_owned(),
                tls_certificate_sha256: "1b".repeat(32),
                candidate_addresses: vec!["https://127.0.0.1:28450".to_owned()],
                revision: 2,
                updated_at_unix_ms: 2,
            },
            owner_device_signature: "1c".repeat(64),
        };
        let connection = KnownWorkspaceConnection {
            workspace_id: workspace_id.clone(),
            display_name: "Trusted workspace".to_owned(),
            kind: WorkspaceEntryKind::TrustedDevice,
            invitation_code: String::new(),
            server_id: None,
            device_id: Some(device_id),
            application_id: None,
            member_card: None,
            personal_workspace_descriptor: Some(descriptor.clone()),
            personal_link_id: None,
            local_alias: None,
            cached_role: Some(WorkspaceCachedRole::CoreAdministrator),
            cached_role_id: Some("core_administrator".to_owned()),
            cached_role_display_name: Some("核心管理员".to_owned()),
            public_description: None,
            cached_role_at_unix_ms: Some(2),
            last_diagnostic: None,
        };
        WorkspaceConnectionStore::upsert(&fixture.profile, connection.clone())
            .expect("descriptor-backed connection");

        let mut stale_authentication_result = connection;
        stale_authentication_result.personal_workspace_descriptor = None;
        WorkspaceConnectionStore::upsert(&fixture.profile, stale_authentication_result)
            .expect("non-downgrading upsert");

        let loaded = WorkspaceConnectionStore::load(&fixture.profile).expect("load connection");
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0].personal_workspace_descriptor.as_ref(),
            Some(&descriptor)
        );
    }

    #[test]
    fn legacy_descriptor_connection_loads_without_redecoding_and_drops_its_invitation() {
        let fixture = TestProfile::new(18);
        let mut connection = descriptor_backed_connection(&fixture, 18, 19);
        connection.invitation_code = "obsolete-invitation-that-must-not-be-decoded".to_owned();
        let directory = fixture.store_directory();
        fs::create_dir_all(&directory).expect("store directory");
        fs::write(
            directory.join(STORE_SLOT_A),
            serde_json::to_vec(&WorkspaceConnectionStoreWire {
                schema_version: STORE_SCHEMA_VERSION,
                owner_person_id: fixture.profile.person_id().as_str().to_owned(),
                generation: 1,
                connections: vec![connection],
                pending_file_window_closes: Vec::new(),
                target_locators: Vec::new(),
            })
            .expect("legacy store"),
        )
        .expect("legacy slot");

        let loaded = WorkspaceConnectionStore::load(&fixture.profile).expect("legacy load");
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].invitation_code.is_empty());
        assert!(loaded[0].personal_workspace_descriptor.is_some());
    }

    #[test]
    fn linked_descriptor_does_not_accept_a_second_invitation_authority() {
        let fixture = TestProfile::new(28);
        let mut connection = descriptor_backed_connection(&fixture, 28, 29);
        connection.personal_link_id = Some("ab".repeat(32));
        connection.invitation_code = "obsolete-invitation".to_owned();
        assert_eq!(
            validate_connections(&[connection], fixture.profile.person_id().as_str()),
            Err("workspace.connection_store_invalid")
        );
    }

    #[test]
    fn stale_link_diagnostics_are_isolated_but_integrity_errors_still_fail() {
        let fixture = TestProfile::new(29);
        let mut linked = descriptor_backed_connection(&fixture, 28, 29);
        linked.personal_link_id = Some("ab".repeat(32));
        let unrelated = descriptor_backed_connection(&fixture, 30, 31);
        for error in [
            "personal.link_not_ready",
            "personal.link_credential_pair_rejected",
        ] {
            let mut connections = vec![linked.clone(), unrelated.clone()];
            project_linked_connection_diagnostics(&mut connections, 100, |_| Err(error))
                .expect("revoked or expired link does not hide unrelated directory entries");
            assert_eq!(connections.len(), 2);
            assert_eq!(connections[1], unrelated);
            assert_eq!(connections[0].personal_link_id, linked.personal_link_id);
            assert_eq!(
                connections[0]
                    .last_diagnostic
                    .as_ref()
                    .expect("connection failure diagnostic")
                    .code,
                error
            );
        }
        for error in [
            "workspace.connection_store_invalid",
            "personal.link_store_invalid",
            "personal.link_connection_binding_invalid",
        ] {
            assert_eq!(
                project_linked_connection_diagnostics(&mut [linked.clone()], 100, |_| Err(error)),
                Err(error),
            );
        }
    }

    #[test]
    fn pending_trusted_connection_still_requires_and_preserves_its_invitation() {
        let (fixture, host) = TestProfile::new_with_registered_device();
        let connection = pending_trusted_connection(&host, 20);
        let invitation_code = connection.invitation_code.clone();
        WorkspaceConnectionStore::upsert(&fixture.profile, connection.clone())
            .expect("pending connection");

        let loaded = WorkspaceConnectionStore::load(&fixture.profile).expect("pending load");
        assert_eq!(loaded[0].invitation_code, invitation_code);
        assert!(loaded[0].personal_workspace_descriptor.is_none());

        let mut missing_invitation = connection;
        missing_invitation.invitation_code.clear();
        assert_eq!(
            validate_connections(&[missing_invitation], fixture.profile.person_id().as_str()),
            Err("workspace.connection_store_invalid")
        );
    }

    #[test]
    fn descriptor_connection_rejects_wrong_owner_scope_and_malformed_signature() {
        let fixture = TestProfile::new(20);
        let valid = descriptor_backed_connection(&fixture, 22, 23);
        validate_connections(
            std::slice::from_ref(&valid),
            fixture.profile.person_id().as_str(),
        )
        .expect("descriptor binding");

        let mut wrong_owner = valid.clone();
        wrong_owner
            .personal_workspace_descriptor
            .as_mut()
            .expect("descriptor")
            .claims
            .person_id = "ff".repeat(32);
        assert_eq!(
            validate_connections(&[wrong_owner], fixture.profile.person_id().as_str()),
            Err("workspace.connection_store_invalid")
        );

        let mut malformed_signature = valid;
        malformed_signature
            .personal_workspace_descriptor
            .as_mut()
            .expect("descriptor")
            .owner_device_signature = "not-hex".to_owned();
        assert_eq!(
            validate_connections(&[malformed_signature], fixture.profile.person_id().as_str()),
            Err("workspace.connection_store_invalid")
        );
    }

    #[test]
    fn trusted_descriptor_replaces_pending_invitation_without_restoring_it() {
        let (fixture, host) = TestProfile::new_with_registered_device();
        let pending = pending_trusted_connection(&host, 24);
        WorkspaceConnectionStore::upsert(&fixture.profile, pending).expect("pending connection");
        let mut descriptor = descriptor_backed_connection(&fixture, 24, 25);
        let device_id = host.license().device_id().as_str().to_owned();
        descriptor.device_id = Some(device_id.clone());
        descriptor
            .personal_workspace_descriptor
            .as_mut()
            .expect("descriptor")
            .claims
            .owner_device_id = device_id;

        WorkspaceConnectionStore::replace_trusted_devices(&fixture.profile, vec![descriptor])
            .expect("descriptor replacement");

        let loaded = WorkspaceConnectionStore::load(&fixture.profile).expect("descriptor load");
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].invitation_code.is_empty());
        assert!(loaded[0].personal_workspace_descriptor.is_some());
    }

    #[test]
    fn local_workspaces_cannot_be_persisted_as_remote_connections() {
        let connection = KnownWorkspaceConnection {
            workspace_id: "workspace-01".into(),
            display_name: "Local".into(),
            kind: WorkspaceEntryKind::LocalPersonal,
            invitation_code: "invite".into(),
            server_id: None,
            device_id: None,
            application_id: None,
            member_card: None,
            personal_workspace_descriptor: None,
            personal_link_id: None,
            local_alias: None,
            cached_role: None,
            cached_role_id: None,
            cached_role_display_name: None,
            public_description: None,
            cached_role_at_unix_ms: None,
            last_diagnostic: None,
        };
        assert_eq!(
            validate_connections(&[connection], &"11".repeat(32)),
            Err("workspace.connection_store_invalid")
        );
    }

    #[test]
    fn concurrent_upserts_and_remove_do_not_lose_connections() {
        let fixture = TestProfile::new(1);
        let signing_key = IdentityCrypto::new()
            .generate_signing_key()
            .expect("server signing key");
        let connections = (1..=16)
            .map(|seed| {
                signed_server_connection(
                    seed,
                    &signing_key,
                    fixture.profile.person_id().as_str(),
                    false,
                )
            })
            .collect::<Vec<_>>();
        let barrier = Arc::new(Barrier::new(connections.len()));
        let handles = connections
            .clone()
            .into_iter()
            .map(|connection| {
                let barrier = Arc::clone(&barrier);
                let profile = fixture.profile.clone();
                thread::spawn(move || {
                    barrier.wait();
                    WorkspaceConnectionStore::upsert(&profile, connection)
                })
            })
            .collect::<Vec<_>>();
        for handle in handles {
            handle.join().expect("upsert thread").expect("upsert");
        }

        let loaded = WorkspaceConnectionStore::load(&fixture.profile).expect("load");
        assert_eq!(loaded.len(), connections.len());
        for connection in &connections {
            assert!(
                loaded
                    .iter()
                    .any(|loaded| loaded.workspace_id == connection.workspace_id)
            );
        }
        assert!(
            WorkspaceConnectionStore::remove(&fixture.profile, &connections[0].workspace_id)
                .expect("remove")
        );
        assert!(
            !WorkspaceConnectionStore::remove(&fixture.profile, &connections[0].workspace_id)
                .expect("remove missing")
        );
    }

    #[test]
    fn conditional_refresh_cannot_recreate_or_overwrite_a_newer_connection() {
        let fixture = TestProfile::new(7);
        let signing_key = IdentityCrypto::new()
            .generate_signing_key()
            .expect("server signing key");
        let original = signed_server_connection(
            401,
            &signing_key,
            fixture.profile.person_id().as_str(),
            false,
        );
        let mut refreshed = original.clone();
        refreshed.local_alias = Some("refreshed".to_owned());
        WorkspaceConnectionStore::upsert_if_current(&fixture.profile, None, original.clone())
            .expect("first join");
        WorkspaceConnectionStore::replace_if_current(
            &fixture.profile,
            &original,
            refreshed.clone(),
        )
        .expect("refresh");
        WorkspaceConnectionStore::replace_if_current(
            &fixture.profile,
            &original,
            refreshed.clone(),
        )
        .expect("identical completion is idempotent");
        assert_eq!(
            WorkspaceConnectionStore::replace_if_current(
                &fixture.profile,
                &original,
                original.clone(),
            ),
            Err("remote.request_context_changed")
        );
        assert_eq!(
            WorkspaceConnectionStore::load(&fixture.profile).expect("current connection"),
            vec![refreshed.clone()]
        );
        WorkspaceConnectionStore::remove(&fixture.profile, &original.workspace_id).expect("forget");
        assert_eq!(
            WorkspaceConnectionStore::replace_if_current(&fixture.profile, &original, refreshed),
            Err("remote.request_context_changed")
        );
        assert!(
            WorkspaceConnectionStore::load(&fixture.profile)
                .expect("forgotten connection stays absent")
                .is_empty()
        );
    }

    #[test]
    fn file_window_pending_closes_are_durable_private_and_source_device_bound() {
        let fixture = TestProfile::new(61);
        let signing_key = IdentityCrypto::new().generate_signing_key().unwrap();
        let original = signed_server_connection(601, &signing_key,
            fixture.profile.person_id().as_str(), true);
        let device = original.member_card.as_ref().unwrap().claims.allowed_devices[0].device_id.clone();
        let other_device = "cb".repeat(16);
        WorkspaceConnectionStore::upsert(&fixture.profile, original.clone()).unwrap();
        let close = PendingFileWindowClose::from_connection(&original, &device, "window-one").unwrap();
        let second = PendingFileWindowClose::from_connection(&original, &other_device, "window-two").unwrap();
        WorkspaceConnectionStore::queue_file_window_close(&fixture.profile, &original, close.clone()).unwrap();
        WorkspaceConnectionStore::queue_file_window_close(&fixture.profile, &original, close.clone()).unwrap();
        WorkspaceConnectionStore::queue_file_window_close(&fixture.profile, &original, second.clone()).unwrap();
        assert_eq!(WorkspaceConnectionStore::load(&fixture.profile).unwrap(), vec![original.clone()],
            "private close delivery metadata must not appear in the connection DTO");
        assert_eq!(WorkspaceConnectionStore::pending_file_window_closes(&fixture.profile, &original, &device).unwrap(), vec![close.clone()]);
        assert_eq!(WorkspaceConnectionStore::pending_file_window_closes(&fixture.profile, &original, &other_device).unwrap(), vec![second.clone()]);

        let mut refreshed = original.clone();
        refreshed.local_alias = Some("ordinary metadata refresh".into());
        WorkspaceConnectionStore::replace_if_current(&fixture.profile, &original, refreshed.clone()).unwrap();
        assert_eq!(WorkspaceConnectionStore::pending_file_window_closes(&fixture.profile, &refreshed, &device).unwrap(), vec![close.clone()],
            "normal connection writes preserve the durable handoff across reload");
        WorkspaceConnectionStore::acknowledge_file_window_close(&fixture.profile, &close).unwrap();
        WorkspaceConnectionStore::acknowledge_file_window_close(&fixture.profile, &close).unwrap();
        assert!(WorkspaceConnectionStore::pending_file_window_closes(&fixture.profile, &refreshed, &device).unwrap().is_empty());
        assert_eq!(WorkspaceConnectionStore::pending_file_window_closes(&fixture.profile, &refreshed, &other_device).unwrap(), vec![second]);

        let mut changed_member = refreshed.clone();
        let card = changed_member.member_card.as_mut().unwrap();
        card.claims.member_id = "cc".repeat(16);
        card.signature = sign(&signing_key, "server.membercard", &card.claims);
        WorkspaceConnectionStore::replace_if_current(&fixture.profile, &refreshed, changed_member.clone()).unwrap();
        assert!(WorkspaceConnectionStore::pending_file_window_closes(&fixture.profile, &changed_member, &other_device).unwrap().is_empty(),
            "a new member binding must not dispatch an old identity's window close");
        let changed_close = PendingFileWindowClose::from_connection(&changed_member, &device, "new-member-window").unwrap();
        WorkspaceConnectionStore::queue_file_window_close(&fixture.profile, &changed_member, changed_close).unwrap();

        let replacement = signed_server_connection(601, &IdentityCrypto::new().generate_signing_key().unwrap(),
            fixture.profile.person_id().as_str(), true);
        WorkspaceConnectionStore::replace_if_current(&fixture.profile, &changed_member, replacement.clone()).unwrap();
        assert!(WorkspaceConnectionStore::pending_file_window_closes(&fixture.profile, &replacement, &other_device).unwrap().is_empty(),
            "a new server key must never inherit the previous source's pending close");
        assert_eq!(WorkspaceConnectionStore::queue_file_window_close(&fixture.profile, &replacement, close),
            Err("remote.request_context_changed"));
    }

    #[test]
    fn file_window_pending_close_write_failure_is_not_an_ack_and_old_wire_is_compatible() {
        let fixture = TestProfile::new(62);
        let signing_key = IdentityCrypto::new().generate_signing_key().unwrap();
        let connection = signed_server_connection(602, &signing_key,
            fixture.profile.person_id().as_str(), true);
        let device = connection.member_card.as_ref().unwrap().claims.allowed_devices[0].device_id.clone();
        let directory = fixture.store_directory();
        fs::create_dir_all(&directory).unwrap();
        let old = serde_json::json!({"schema_version": STORE_SCHEMA_VERSION,
            "owner_person_id": fixture.profile.person_id().as_str(), "generation": 1,
            "connections": [connection.clone()]});
        fs::write(directory.join(STORE_SLOT_A), serde_json::to_vec(&old).unwrap()).unwrap();
        assert_eq!(WorkspaceConnectionStore::load(&fixture.profile).unwrap(), vec![connection.clone()]);
        assert!(WorkspaceConnectionStore::pending_file_window_closes(&fixture.profile, &connection, &device).unwrap().is_empty());
        // The alternate slot cannot be written. The valid old slot remains the
        // sole source of truth, so enqueue failure cannot be a pending ACK.
        fs::create_dir(directory.join(STORE_SLOT_B)).unwrap();
        let close = PendingFileWindowClose::from_connection(&connection, &device, "window-one").unwrap();
        assert_eq!(WorkspaceConnectionStore::queue_file_window_close(&fixture.profile, &connection, close),
            Err("workspace.connection_store_unavailable"));
        assert_eq!(WorkspaceConnectionStore::load(&fixture.profile).unwrap(), vec![connection]);
    }

    #[test]
    fn corrupt_newest_slot_falls_back_but_no_valid_slot_blocks_overwrite() {
        let fixture = TestProfile::new(2);
        let signing_key = IdentityCrypto::new()
            .generate_signing_key()
            .expect("server signing key");
        let first = signed_server_connection(
            101,
            &signing_key,
            fixture.profile.person_id().as_str(),
            false,
        );
        let second = signed_server_connection(
            102,
            &signing_key,
            fixture.profile.person_id().as_str(),
            false,
        );
        WorkspaceConnectionStore::upsert(&fixture.profile, first.clone()).expect("first upsert");
        WorkspaceConnectionStore::upsert(&fixture.profile, second.clone()).expect("second upsert");
        let directory = fixture.store_directory();
        let a_path = directory.join(STORE_SLOT_A);
        let b_path = directory.join(STORE_SLOT_B);
        fs::write(&b_path, b"{corrupt-newest").expect("corrupt newest");

        assert_eq!(
            WorkspaceConnectionStore::load(&fixture.profile).expect("fallback"),
            vec![first]
        );
        fs::write(&a_path, b"{corrupt-fallback").expect("corrupt fallback");
        let a_before = fs::read(&a_path).expect("a before");
        let b_before = fs::read(&b_path).expect("b before");
        assert_eq!(
            WorkspaceConnectionStore::upsert(&fixture.profile, second),
            Err("workspace.connection_store_invalid")
        );
        assert_eq!(fs::read(&a_path).expect("a after"), a_before);
        assert_eq!(fs::read(&b_path).expect("b after"), b_before);

        let single_corrupt = TestProfile::new(3);
        let single_directory = single_corrupt.store_directory();
        fs::create_dir_all(&single_directory).expect("single directory");
        fs::write(single_directory.join(STORE_SLOT_A), b"{corrupt-only-slot")
            .expect("single corrupt slot");
        assert_eq!(
            WorkspaceConnectionStore::load(&single_corrupt.profile),
            Err("workspace.connection_store_invalid")
        );
        assert!(!single_directory.join(STORE_SLOT_B).exists());
    }

    #[test]
    fn target_locator_schema_one_migrates_without_changing_signed_candidates_or_known_metadata() {
        let fixture = TestProfile::new(701);
        let key = IdentityCrypto::new().generate_signing_key().unwrap();
        let connection = signed_server_connection(701, &key, fixture.profile.person_id().as_str(), true);
        let scope = locator_scope(&fixture, 1);
        let target = server_locator_target(&connection);
        let selector = LocatorAccountSelector::for_connection(&connection).unwrap();
        let directory = fixture.store_directory();
        fs::create_dir_all(&directory).unwrap();
        let old = serde_json::json!({"schema_version": 1,
            "owner_person_id": fixture.profile.person_id().as_str(), "generation": 7,
            "connections": [connection.clone()]});
        let old_bytes = serde_json::to_vec(&old).unwrap();
        fs::write(directory.join(STORE_SLOT_A), &old_bytes).unwrap();

        let original = WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&selector)).unwrap();
        assert_eq!(original.selection_kind, TargetLocatorSelectionKind::SignedCandidates);
        assert_eq!(original.locator_revision, 0);
        let saved = WorkspaceConnectionStore::set_target_locator(&scope, &target, &selector,
            &connection, Some(0), Some("https://DDNS.example:443/")).unwrap();
        assert_eq!(saved.candidate_addresses, vec!["https://ddns.example:443"]);
        assert_eq!(saved.locator_revision, 8);
        assert_eq!(fs::read(directory.join(STORE_SLOT_A)).unwrap(), old_bytes,
            "migration must commit the alternate slot and retain the valid legacy slot");
        assert_eq!(WorkspaceConnectionStore::load(&fixture.profile).unwrap(), vec![connection.clone()]);
        let migrated: serde_json::Value = serde_json::from_slice(&fs::read(directory.join(STORE_SLOT_B)).unwrap()).unwrap();
        assert_eq!(migrated["schema_version"], 2);
        assert_eq!(migrated["target_locators"].as_array().unwrap().len(), 1);

        let mut refreshed = connection.clone();
        refreshed.local_alias = Some("metadata refresh".into());
        WorkspaceConnectionStore::replace_if_current(&fixture.profile, &connection, refreshed.clone()).unwrap();
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&selector)).unwrap(), saved);
        assert_eq!(WorkspaceConnectionStore::load(&fixture.profile).unwrap(), vec![refreshed.clone()]);
        let cleared = WorkspaceConnectionStore::set_target_locator(&scope, &target, &selector,
            &refreshed, Some(saved.locator_revision), None).unwrap();
        assert_eq!(cleared.selection_kind, TargetLocatorSelectionKind::SignedCandidates);
        assert_eq!(cleared.candidate_addresses, original.candidate_addresses);
        assert!(cleared.locator_revision > saved.locator_revision);
        assert_eq!(WorkspaceConnectionStore::set_target_locator(&scope, &target, &selector,
            &refreshed, Some(saved.locator_revision), Some("https://stale.example:443")),
            Err("remote.request_context_changed"));
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&selector)).unwrap(), cleared);
    }

    #[test]
    fn target_locator_isolates_device_target_key_and_each_server_member_or_application() {
        let fixture = TestProfile::new(702);
        let signing_key = IdentityCrypto::new().generate_signing_key().unwrap();
        let alice = signed_server_connection(702, &signing_key, fixture.profile.person_id().as_str(), true);
        let scope = locator_scope(&fixture, 1);
        let target = server_locator_target(&alice);
        let alice_selector = LocatorAccountSelector::for_connection(&alice).unwrap();
        WorkspaceConnectionStore::upsert(&fixture.profile, alice.clone()).unwrap();
        let alice_locator = WorkspaceConnectionStore::set_target_locator(&scope, &target, &alice_selector,
            &alice, Some(0), Some("https://alice.example:28451")).unwrap();

        let unknown = WorkspaceConnectionStore::resolve_target_locator(&scope, &target, None).unwrap();
        assert_eq!(unknown.selection_kind, TargetLocatorSelectionKind::SignedCandidates);
        let attempt = unknown.with_temporary_locator(Some("https://first.example:28451")).unwrap();
        assert_eq!(attempt.selection_kind, TargetLocatorSelectionKind::TemporaryOverride);
        assert_eq!(attempt.candidate_addresses, vec!["https://first.example:28451"]);
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&alice_selector)).unwrap(), alice_locator);
        let other_device = locator_scope(&fixture, 2);
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&other_device, &target, Some(&alice_selector)).unwrap().selection_kind,
            TargetLocatorSelectionKind::SignedCandidates);
        let changed_key_connection = signed_server_connection(702, &IdentityCrypto::new().generate_signing_key().unwrap(),
            fixture.profile.person_id().as_str(), true);
        let changed_target = server_locator_target(&changed_key_connection);
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &changed_target, Some(&alice_selector)).unwrap().selection_kind,
            TargetLocatorSelectionKind::SignedCandidates);
        assert_eq!(WorkspaceConnectionStore::set_target_locator(&scope, &changed_target, &alice_selector,
            &alice, None, Some("https://wrong-target.example:443")), Err("remote.request_context_changed"));

        let mut bob = alice.clone();
        let card = bob.member_card.as_mut().unwrap();
        card.claims.member_id = "ba".repeat(16);
        card.signature = sign(&signing_key, "server.membercard", &card.claims);
        let bob_selector = LocatorAccountSelector::for_connection(&bob).unwrap();
        WorkspaceConnectionStore::replace_if_current(&fixture.profile, &alice, bob.clone()).unwrap();
        assert_eq!(WorkspaceConnectionStore::set_target_locator_if_binding(&scope, &target, &bob_selector,
            &bob, &alice_locator.locator_binding_id, 0, Some("https://late-alice.example:443")),
            Err("remote.request_context_changed"), "an account switch must reject an old editor even when both revisions were zero");
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&bob_selector)).unwrap().selection_kind,
            TargetLocatorSelectionKind::SignedCandidates);
        WorkspaceConnectionStore::set_target_locator(&scope, &target, &bob_selector,
            &bob, Some(0), Some("https://bob.example:28451")).unwrap();
        let mut pending = bob.clone();
        pending.member_card = None;
        pending.application_id = Some("ab".repeat(16));
        let pending_selector = LocatorAccountSelector::for_connection(&pending).unwrap();
        WorkspaceConnectionStore::replace_if_current(&fixture.profile, &bob, pending.clone()).unwrap();
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&pending_selector)).unwrap().selection_kind,
            TargetLocatorSelectionKind::SignedCandidates);
        WorkspaceConnectionStore::set_target_locator(&scope, &target, &pending_selector,
            &pending, Some(0), Some("https://pending.example:28451")).unwrap();
        WorkspaceConnectionStore::replace_if_current(&fixture.profile, &pending, alice).unwrap();
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&alice_selector)).unwrap(), alice_locator,
            "the single KnownWorkspace row must not collapse account-isolated locator records");
    }

    #[test]
    fn target_locator_personal_refresh_keeps_address_and_does_not_rewrite_descriptor_or_trust() {
        let (fixture, owner) = TestProfile::new_with_registered_device();
        let descriptor = yichen_interconnect::create_personal_workspace_descriptor(
            &owner, "71".repeat(16), "Personal locator fixture", &[1], "72".repeat(32),
            vec!["https://192.168.5.2:28450".into()], 1, 2_000).unwrap();
        let mut connection = descriptor_backed_connection(&fixture, 0x71, 0x72);
        connection.device_id = Some(descriptor.claims.owner_device_id.clone());
        connection.personal_workspace_descriptor = Some(descriptor.clone());
        let scope = locator_scope(&fixture, 3);
        let target = VerifiedLocatorTarget::from_personal_descriptor(&descriptor, owner.license()).unwrap();
        let selector = LocatorAccountSelector::for_connection(&connection).unwrap();
        WorkspaceConnectionStore::upsert(&fixture.profile, connection.clone()).unwrap();
        let saved = WorkspaceConnectionStore::set_target_locator(&scope, &target, &selector,
            &connection, Some(0), Some("https://personal.example:28450")).unwrap();
        WorkspaceConnectionStore::replace_trusted_devices(&fixture.profile, vec![connection.clone()]).unwrap();
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&selector)).unwrap(), saved);
        assert_eq!(WorkspaceConnectionStore::load(&fixture.profile).unwrap()[0].personal_workspace_descriptor, Some(descriptor));
        let mut wrong_person = scope.clone();
        wrong_person.native.owner_person_id = "f1".repeat(32);
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&wrong_person, &target, Some(&selector)),
            Err("workspace.target_locator_target_invalid"));
    }

    #[test]
    fn target_locator_failed_schema_one_migration_retains_old_slot_and_unknown_version_never_falls_back() {
        let fixture = TestProfile::new(703);
        let key = IdentityCrypto::new().generate_signing_key().unwrap();
        let connection = signed_server_connection(703, &key, fixture.profile.person_id().as_str(), true);
        let scope = locator_scope(&fixture, 1);
        let target = server_locator_target(&connection);
        let selector = LocatorAccountSelector::for_connection(&connection).unwrap();
        let directory = fixture.store_directory();
        fs::create_dir_all(&directory).unwrap();
        let old_bytes = serde_json::to_vec(&serde_json::json!({"schema_version": 1,
            "owner_person_id": fixture.profile.person_id().as_str(), "generation": 1,
            "connections": [connection.clone()]})).unwrap();
        fs::write(directory.join(STORE_SLOT_A), &old_bytes).unwrap();
        fs::create_dir(directory.join(STORE_SLOT_B)).unwrap();
        assert_eq!(WorkspaceConnectionStore::set_target_locator(&scope, &target, &selector,
            &connection, Some(0), Some("https://failure.example:28451")), Err("workspace.connection_store_unavailable"));
        assert_eq!(fs::read(directory.join(STORE_SLOT_A)).unwrap(), old_bytes);
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&selector)).unwrap().selection_kind,
            TargetLocatorSelectionKind::SignedCandidates);

        fs::remove_dir(directory.join(STORE_SLOT_B)).unwrap();
        let future = serde_json::to_vec(&serde_json::json!({"schema_version": 3,
            "owner_person_id": fixture.profile.person_id().as_str(), "generation": 9,
            "connections": [connection.clone()], "future_locator_state": {"do_not_fallback": true}})).unwrap();
        fs::write(directory.join(STORE_SLOT_B), &future).unwrap();
        assert_eq!(WorkspaceConnectionStore::load(&fixture.profile), Err("workspace.connection_store_version_unsupported"));
        assert_eq!(WorkspaceConnectionStore::set_target_locator(&scope, &target, &selector,
            &connection, None, Some("https://must-not-write.example:443")), Err("workspace.connection_store_version_unsupported"));
        assert_eq!(fs::read(directory.join(STORE_SLOT_A)).unwrap(), old_bytes);
        assert_eq!(fs::read(directory.join(STORE_SLOT_B)).unwrap(), future);
    }

    #[test]
    fn target_locator_authenticated_application_member_transition_is_one_atomic_save() {
        let fixture = TestProfile::new(711);
        let key = IdentityCrypto::new().generate_signing_key().unwrap();
        let member = signed_server_connection(711, &key, fixture.profile.person_id().as_str(), true);
        let mut application = member.clone();
        application.member_card = None;
        application.application_id = Some("a1".repeat(16));
        let scope = locator_scope(&fixture, 1);
        let target = server_locator_target(&member);
        let application_selector = LocatorAccountSelector::for_connection(&application).unwrap();
        let member_selector = LocatorAccountSelector::for_connection(&member).unwrap();
        WorkspaceConnectionStore::upsert(&fixture.profile, application.clone()).unwrap();
        let used = WorkspaceConnectionStore::set_target_locator(&scope, &target, &application_selector,
            &application, Some(0), Some("https://application.example:28451")).unwrap();
        let generation = locator_store_generation(&fixture);

        WorkspaceConnectionStore::upsert_authenticated_with_locator(&scope, &target,
            Some(&application), member.clone(), &used).unwrap();
        assert_eq!(locator_store_generation(&fixture), generation + 1,
            "Known and newly authenticated member address share one dual-slot commit");
        assert_eq!(WorkspaceConnectionStore::load(&fixture.profile).unwrap(), vec![member.clone()]);
        let resolved = WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&member_selector)).unwrap();
        assert_eq!(resolved.target_locator(), used.target_locator());
        assert_eq!(resolved.locator_revision, generation + 1);
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&application_selector)).unwrap(), used);
        WorkspaceConnectionStore::upsert_authenticated_with_locator(&scope, &target,
            Some(&application), member, &used).unwrap();
        assert_eq!(locator_store_generation(&fixture), generation + 1, "idempotent metadata receipt");
    }

    #[test]
    fn target_locator_unknown_server_target_uses_no_fabricated_account_and_keeps_native_fence() {
        let fixture = TestProfile::new(717);
        let key = IdentityCrypto::new().generate_signing_key().unwrap();
        let member = signed_server_connection(717, &key, fixture.profile.person_id().as_str(), true);
        let scope = locator_scope(&fixture, 1);
        let target = server_locator_target(&member);
        let unknown = WorkspaceConnectionStore::resolve_target_locator(&scope, &target, None).unwrap();
        assert_eq!(unknown.selection_kind, TargetLocatorSelectionKind::SignedCandidates);
        assert_eq!(unknown.locator_revision, 0);
        assert!(unknown.locator_binding_id.is_empty());
        assert_eq!(unknown.candidate_addresses, vec!["https://127.0.0.1:28451"]);
        for invalid in [LocatorAccountSelector::ServerApplication("0".repeat(32)),
            LocatorAccountSelector::ServerMember("0".repeat(32)), LocatorAccountSelector::PersonalDevice] {
            assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&invalid)),
                Err("workspace.target_locator_account_unavailable"));
        }
        let used = unknown.with_temporary_locator(Some("https://authenticated.example:28451")).unwrap();
        let other_device = locator_scope(&fixture, 2);
        assert_eq!(WorkspaceConnectionStore::upsert_authenticated_with_locator(&other_device, &target,
            None, member.clone(), &used), Err("remote.request_context_changed"));
        assert!(WorkspaceConnectionStore::load(&fixture.profile).unwrap().is_empty());
        WorkspaceConnectionStore::upsert_authenticated_with_locator(&scope, &target,
            None, member.clone(), &used).unwrap();
        let member_selector = LocatorAccountSelector::for_connection(&member).unwrap();
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&member_selector)).unwrap().target_locator(),
            Some("https://authenticated.example:28451"));
    }

    #[test]
    fn target_locator_authenticated_unknown_account_never_borrows_or_erases_another_address() {
        let fixture = TestProfile::new(712);
        let key = IdentityCrypto::new().generate_signing_key().unwrap();
        let member = signed_server_connection(712, &key, fixture.profile.person_id().as_str(), true);
        let scope = locator_scope(&fixture, 1);
        let target = server_locator_target(&member);
        let selector = LocatorAccountSelector::for_connection(&member).unwrap();
        WorkspaceConnectionStore::upsert(&fixture.profile, member.clone()).unwrap();
        let saved = WorkspaceConnectionStore::set_target_locator(&scope, &target, &selector,
            &member, Some(0), Some("https://member.example:28451")).unwrap();
        let unknown = WorkspaceConnectionStore::resolve_target_locator(&scope, &target, None).unwrap();
        assert_eq!(unknown.selection_kind, TargetLocatorSelectionKind::SignedCandidates);
        assert!(unknown.locator_binding_id.is_empty());
        assert_eq!(unknown.candidate_addresses, vec!["https://127.0.0.1:28451"]);
        let mut refreshed = member.clone();
        refreshed.local_alias = Some("authenticated metadata".into());
        WorkspaceConnectionStore::upsert_authenticated_with_locator(&scope, &target,
            Some(&member), refreshed.clone(), &unknown).unwrap();
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&selector)).unwrap(), saved);

        let temporary = WorkspaceConnectionStore::resolve_target_locator(&scope, &target, None).unwrap()
            .with_temporary_locator(Some("https://explicit.example:28451")).unwrap();
        WorkspaceConnectionStore::upsert_authenticated_with_locator(&scope, &target,
            Some(&refreshed), refreshed.clone(), &temporary).unwrap();
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&selector)).unwrap().target_locator(),
            Some("https://explicit.example:28451"));
        let generation = locator_store_generation(&fixture);
        WorkspaceConnectionStore::upsert_authenticated_with_locator(&scope, &target,
            Some(&refreshed), refreshed.clone(), &temporary).unwrap();
        assert_eq!(locator_store_generation(&fixture), generation, "the already committed exact effect is idempotent");
    }

    #[test]
    fn target_locator_authenticated_late_edits_and_changed_known_fail_without_partial_metadata() {
        let fixture = TestProfile::new(713);
        let key = IdentityCrypto::new().generate_signing_key().unwrap();
        let member = signed_server_connection(713, &key, fixture.profile.person_id().as_str(), true);
        let scope = locator_scope(&fixture, 1);
        let target = server_locator_target(&member);
        let selector = LocatorAccountSelector::for_connection(&member).unwrap();
        WorkspaceConnectionStore::upsert(&fixture.profile, member.clone()).unwrap();
        let attempt = WorkspaceConnectionStore::resolve_target_locator(&scope, &target, None).unwrap()
            .with_temporary_locator(Some("https://late-network.example:28451")).unwrap();
        let edited = WorkspaceConnectionStore::set_target_locator(&scope, &target, &selector,
            &member, Some(0), Some("https://user-edit.example:28451")).unwrap();
        let mut refreshed = member.clone();
        refreshed.local_alias = Some("must not partially commit".into());
        let generation = locator_store_generation(&fixture);
        assert_eq!(WorkspaceConnectionStore::upsert_authenticated_with_locator(&scope, &target,
            Some(&member), refreshed.clone(), &attempt), Err("remote.request_context_changed"));
        assert_eq!(locator_store_generation(&fixture), generation);
        assert_eq!(WorkspaceConnectionStore::load(&fixture.profile).unwrap(), vec![member.clone()]);
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&selector)).unwrap(), edited);

        let fresh = WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&selector)).unwrap();
        WorkspaceConnectionStore::remove(&fixture.profile, &member.workspace_id).unwrap();
        assert_eq!(WorkspaceConnectionStore::upsert_authenticated_with_locator(&scope, &target,
            Some(&member), refreshed.clone(), &fresh), Err("remote.request_context_changed"));
        WorkspaceConnectionStore::upsert(&fixture.profile, member.clone()).unwrap();
        let other_key = server_locator_target(&signed_server_connection(713,
            &IdentityCrypto::new().generate_signing_key().unwrap(), fixture.profile.person_id().as_str(), true));
        assert_eq!(WorkspaceConnectionStore::upsert_authenticated_with_locator(&scope, &other_key,
            Some(&member), refreshed, &fresh), Err("remote.request_context_changed"));
    }

    #[test]
    fn target_locator_authenticated_inheritance_keeps_member_edits_and_checks_only_used_source() {
        let fixture = TestProfile::new(714);
        let key = IdentityCrypto::new().generate_signing_key().unwrap();
        let member = signed_server_connection(714, &key, fixture.profile.person_id().as_str(), true);
        let mut application = member.clone();
        application.member_card = None;
        application.application_id = Some("a4".repeat(16));
        let scope = locator_scope(&fixture, 1);
        let target = server_locator_target(&member);
        let member_selector = LocatorAccountSelector::for_connection(&member).unwrap();
        let application_selector = LocatorAccountSelector::for_connection(&application).unwrap();
        WorkspaceConnectionStore::upsert(&fixture.profile, member.clone()).unwrap();
        let member_address = WorkspaceConnectionStore::set_target_locator(&scope, &target, &member_selector,
            &member, Some(0), Some("https://member-preference.example:28451")).unwrap();
        WorkspaceConnectionStore::replace_if_current(&fixture.profile, &member, application.clone()).unwrap();
        let used = WorkspaceConnectionStore::set_target_locator(&scope, &target, &application_selector,
            &application, Some(0), Some("https://application.example:28451")).unwrap();
        WorkspaceConnectionStore::upsert_authenticated_with_locator(&scope, &target,
            Some(&application), member.clone(), &used).unwrap();
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&member_selector)).unwrap(), member_address);
        let cleared = WorkspaceConnectionStore::set_target_locator(&scope, &target, &member_selector,
            &member, Some(member_address.locator_revision), None).unwrap();
        WorkspaceConnectionStore::replace_if_current(&fixture.profile, &member, application.clone()).unwrap();
        let used = WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&application_selector)).unwrap();
        WorkspaceConnectionStore::upsert_authenticated_with_locator(&scope, &target,
            Some(&application), member.clone(), &used).unwrap();
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&member_selector)).unwrap(), cleared,
            "an explicit member clear is not absent and must never inherit the application override");

        let mut other_member = member.clone();
        let card = other_member.member_card.as_mut().unwrap();
        card.claims.member_id = "a5".repeat(16);
        card.signature = sign(&key, "server.membercard", &card.claims);
        WorkspaceConnectionStore::replace_if_current(&fixture.profile, &member, application.clone()).unwrap();
        let used = WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&application_selector)).unwrap();
        WorkspaceConnectionStore::set_target_locator(&scope, &target, &application_selector,
            &application, Some(used.locator_revision), Some("https://changed-application.example:28451")).unwrap();
        assert_eq!(WorkspaceConnectionStore::upsert_authenticated_with_locator(&scope, &target,
            Some(&application), other_member.clone(), &used), Err("remote.request_context_changed"));
        let fresh = WorkspaceConnectionStore::resolve_target_locator(&scope, &target, Some(&application_selector)).unwrap();
        let unrelated = signed_server_connection(715, &key, fixture.profile.person_id().as_str(), true);
        WorkspaceConnectionStore::upsert(&fixture.profile, unrelated).unwrap();
        WorkspaceConnectionStore::upsert_authenticated_with_locator(&scope, &target,
            Some(&application), other_member.clone(), &fresh).unwrap();
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target,
            Some(&LocatorAccountSelector::for_connection(&other_member).unwrap())).unwrap().target_locator(),
            Some("https://changed-application.example:28451"), "unrelated store generations are not revocation");
    }

    #[test]
    fn target_locator_authenticated_save_failure_keeps_original_known_and_locator_together() {
        let fixture = TestProfile::new(716);
        let key = IdentityCrypto::new().generate_signing_key().unwrap();
        let member = signed_server_connection(716, &key, fixture.profile.person_id().as_str(), true);
        let mut application = member.clone();
        application.member_card = None;
        application.application_id = Some("a6".repeat(16));
        let scope = locator_scope(&fixture, 1);
        let target = server_locator_target(&member);
        WorkspaceConnectionStore::upsert(&fixture.profile, application.clone()).unwrap();
        let used = WorkspaceConnectionStore::resolve_target_locator(&scope, &target, None).unwrap()
            .with_temporary_locator(Some("https://uncommitted.example:28451")).unwrap();
        let directory = fixture.store_directory();
        let original = fs::read(directory.join(STORE_SLOT_A)).unwrap();
        fs::create_dir(directory.join(STORE_SLOT_B)).unwrap();
        assert_eq!(WorkspaceConnectionStore::upsert_authenticated_with_locator(&scope, &target,
            Some(&application), member.clone(), &used), Err("workspace.connection_store_unavailable"));
        assert_eq!(fs::read(directory.join(STORE_SLOT_A)).unwrap(), original);
        assert_eq!(WorkspaceConnectionStore::load(&fixture.profile).unwrap(), vec![application]);
        assert_eq!(WorkspaceConnectionStore::resolve_target_locator(&scope, &target,
            Some(&LocatorAccountSelector::for_connection(&member).unwrap())).unwrap().selection_kind,
            TargetLocatorSelectionKind::SignedCandidates);
    }

    fn locator_store_generation(fixture: &TestProfile) -> u64 {
        let directory = fixture.store_directory();
        let a = read_slot(&directory.join(STORE_SLOT_A), fixture.profile.person_id().as_str());
        let b = read_slot(&directory.join(STORE_SLOT_B), fixture.profile.person_id().as_str());
        select_current(&a, &b).unwrap().unwrap().generation
    }

    fn locator_scope(fixture: &TestProfile, device_seed: u8) -> crate::auth::AuthenticatedInterconnectScope {
        let person = fixture.profile.person_id().as_str().to_owned();
        let device = format!("{device_seed:02x}").repeat(16);
        crate::auth::AuthenticatedInterconnectScope {
            epoch: "synthetic-target-locator-scope".into(),
            native: crate::auth::AuthenticatedNativeIdentityContext {
                native_principal_id: crate::auth::native_device_principal_id(&person, &device).unwrap(),
                owner_person_id: person,
                device_id: device,
                account_name: "target-locator-fixture".into(),
                display_name: "Target locator fixture".into(),
                personal_workspace_id: fixture.profile.personal_workspace_id().into(),
            },
            profile: fixture.profile.clone(),
            identity_public_key: "f2".repeat(32),
            device_public_key: "f3".repeat(32),
        }
    }

    fn server_locator_target(connection: &KnownWorkspaceConnection) -> VerifiedLocatorTarget {
        let WorkspaceInvitation::Server { server_license } = decode_invitation_code(&connection.invitation_code).unwrap()
            else { panic!("server fixture"); };
        VerifiedLocatorTarget::from_server_license(&server_license).unwrap()
    }

    #[test]
    fn generation_overflow_is_reported_without_writing_the_other_slot() {
        let fixture = TestProfile::new(4);
        let signing_key = IdentityCrypto::new()
            .generate_signing_key()
            .expect("server signing key");
        let connection = signed_server_connection(
            201,
            &signing_key,
            fixture.profile.person_id().as_str(),
            false,
        );
        let directory = fixture.store_directory();
        fs::create_dir_all(&directory).expect("store directory");
        let a_path = directory.join(STORE_SLOT_A);
        fs::write(
            &a_path,
            serde_json::to_vec(&WorkspaceConnectionStoreWire {
                schema_version: STORE_SCHEMA_VERSION,
                owner_person_id: fixture.profile.person_id().as_str().to_owned(),
                generation: u64::MAX,
                connections: vec![connection.clone()],
                pending_file_window_closes: Vec::new(),
                target_locators: Vec::new(),
            })
            .expect("wire"),
        )
        .expect("max generation slot");
        let before = fs::read(&a_path).expect("before");

        assert_eq!(
            WorkspaceConnectionStore::upsert(&fixture.profile, connection),
            Err("workspace.connection_store_generation_exhausted")
        );
        assert_eq!(fs::read(&a_path).expect("after"), before);
        assert!(!directory.join(STORE_SLOT_B).exists());
    }

    #[test]
    fn persisted_server_binding_and_member_card_signature_are_enforced() {
        let fixture = TestProfile::new(5);
        let signing_key = IdentityCrypto::new()
            .generate_signing_key()
            .expect("server signing key");
        let valid = signed_server_connection(
            301,
            &signing_key,
            fixture.profile.person_id().as_str(),
            true,
        );
        validate_connections(
            std::slice::from_ref(&valid),
            fixture.profile.person_id().as_str(),
        )
        .expect("valid binding");

        let mut wrong_workspace = valid.clone();
        wrong_workspace.workspace_id = "ff".repeat(16);
        assert!(
            validate_connections(&[wrong_workspace], fixture.profile.person_id().as_str()).is_err()
        );
        let mut wrong_server = valid.clone();
        wrong_server.server_id = Some("ee".repeat(16));
        assert!(
            validate_connections(&[wrong_server], fixture.profile.person_id().as_str()).is_err()
        );
        let mut wrong_kind = valid.clone();
        wrong_kind.kind = WorkspaceEntryKind::TrustedDevice;
        assert!(validate_connections(&[wrong_kind], fixture.profile.person_id().as_str()).is_err());
        let mut unexpected_device = valid.clone();
        unexpected_device.device_id = Some("dd".repeat(16));
        assert!(
            validate_connections(&[unexpected_device], fixture.profile.person_id().as_str())
                .is_err()
        );
        let mut wrong_person = valid.clone();
        wrong_person
            .member_card
            .as_mut()
            .expect("member card")
            .claims
            .person_id = "cc".repeat(32);
        assert!(
            validate_connections(&[wrong_person], fixture.profile.person_id().as_str()).is_err()
        );
        let other_signing_key = IdentityCrypto::new()
            .generate_signing_key()
            .expect("other signing key");
        let mut wrong_signature = valid.clone();
        wrong_signature.member_card = signed_server_connection(
            301,
            &other_signing_key,
            fixture.profile.person_id().as_str(),
            true,
        )
        .member_card;
        assert!(
            validate_connections(&[wrong_signature], fixture.profile.person_id().as_str()).is_err()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_process_lock_uses_exclusive_kernel_sharing() {
        let fixture = TestProfile::new(6);
        let directory = fixture.store_directory();
        fs::create_dir_all(&directory).expect("store directory");
        let _first = acquire_process_lock(&directory).expect("first lock");
        assert!(matches!(
            acquire_process_lock(&directory),
            Err("workspace.connection_store_busy")
        ));
    }

    fn signed_server_connection(
        seed: u64,
        signing_key: &SigningKeyHandle,
        person_id: &str,
        include_member_card: bool,
    ) -> KnownWorkspaceConnection {
        let server_id = format!("{:032x}", seed + 1);
        let workspace_id = format!("{:032x}", seed + 10_000);
        let license_claims = ServerLicenseClaims {
            schema_version: SERVER_LICENSE_SCHEMA_VERSION,
            server_id: server_id.clone(),
            workspace_id: workspace_id.clone(),
            display_name: format!("Server {seed}"),
            server_public_key: hex(signing_key.public_key().as_bytes()),
            tls_server_name: format!("{server_id}.yichen.local"),
            tls_certificate_der_base64: "YWJj".to_owned(),
            tls_certificate_sha256: "ab".repeat(32),
            candidate_addresses: vec!["https://127.0.0.1:28451".to_owned()],
            registration_path: SERVER_REGISTRATION_PATH.to_owned(),
            created_at_unix_ms: 1_000,
            expires_at_unix_ms: Some(10_000_000),
        };
        let license = ServerLicense {
            signature: sign(signing_key, "server.license", &license_claims),
            claims: license_claims,
        };
        let member_card = include_member_card.then(|| {
            let claims = ServerMemberCardClaims {
                account_authorization: None,
                schema_version: SERVER_MEMBER_CARD_SCHEMA_VERSION,
                server_id: server_id.clone(),
                workspace_id: workspace_id.clone(),
                member_id: format!("{:032x}", seed + 20_000),
                person_id: person_id.to_owned(),
                role: ServerMemberRole::Member,
                primary_role_id: yichen_contracts::SERVER_ROLE_MEMBER_ID.to_owned(),
                status: ServerMemberStatus::Active,
                group_ids: vec![SERVER_MEMBER_CARD_DEFAULT_GROUP.to_owned()],
                allowed_devices: vec![ServerMemberDeviceClaim {
                    device_id: format!("{:032x}", seed + 30_000),
                    device_public_key: format!("{:064x}", seed + 40_000),
                }],
                policy_generation: 1,
                issued_at_unix_ms: 2_000,
                expires_at_unix_ms: 9_000_000,
            };
            ServerMemberCard {
                signature: sign(signing_key, "server.membercard", &claims),
                claims,
            }
        });
        KnownWorkspaceConnection {
            workspace_id,
            display_name: format!("Server {seed}"),
            kind: WorkspaceEntryKind::Server,
            invitation_code: encode_invitation_code(&WorkspaceInvitation::Server {
                server_license: license,
            })
            .expect("invitation code"),
            server_id: Some(server_id),
            device_id: None,
            application_id: None,
            member_card,
            personal_workspace_descriptor: None,
            personal_link_id: None,
            local_alias: None,
            cached_role: None,
            cached_role_id: None,
            cached_role_display_name: None,
            public_description: None,
            cached_role_at_unix_ms: None,
            last_diagnostic: None,
        }
    }

    fn descriptor_backed_connection(
        fixture: &TestProfile,
        workspace_seed: u8,
        device_seed: u8,
    ) -> KnownWorkspaceConnection {
        let workspace_id = format!("{workspace_seed:02x}").repeat(16);
        let device_id = format!("{device_seed:02x}").repeat(16);
        KnownWorkspaceConnection {
            workspace_id: workspace_id.clone(),
            display_name: "Trusted workspace".to_owned(),
            kind: WorkspaceEntryKind::TrustedDevice,
            invitation_code: String::new(),
            server_id: None,
            device_id: Some(device_id.clone()),
            application_id: None,
            member_card: None,
            personal_workspace_descriptor: Some(PersonalWorkspaceDescriptor {
                claims: PersonalWorkspaceDescriptorClaims {
                    schema_version: PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
                    descriptor_id: "31".repeat(32),
                    person_id: fixture.profile.person_id().as_str().to_owned(),
                    owner_device_id: device_id,
                    owner_device_public_key: "32".repeat(32),
                    workspace_id,
                    display_name: "Trusted workspace".to_owned(),
                    tls_certificate_der_base64: "AQ".to_owned(),
                    tls_certificate_sha256: "33".repeat(32),
                    candidate_addresses: vec!["https://127.0.0.1:28450".to_owned()],
                    revision: 1,
                    updated_at_unix_ms: 1,
                },
                owner_device_signature: "34".repeat(64),
            }),
            personal_link_id: None,
            local_alias: None,
            cached_role: Some(WorkspaceCachedRole::CoreAdministrator),
            cached_role_id: Some("core_administrator".to_owned()),
            cached_role_display_name: Some("核心管理员".to_owned()),
            public_description: None,
            cached_role_at_unix_ms: Some(1),
            last_diagnostic: None,
        }
    }

    fn pending_trusted_connection(
        host: &RegisteredDevice,
        workspace_seed: u8,
    ) -> KnownWorkspaceConnection {
        let workspace_id = format!("{workspace_seed:02x}").repeat(16);
        let device_id = host.license().device_id().as_str().to_owned();
        let tls_identity = generate_tls_identity(&device_id).expect("host TLS identity");
        let invitation = create_trusted_device_invitation(
            host,
            workspace_id.clone(),
            "Pending workspace",
            vec!["https://127.0.0.1:28450".to_owned()],
            &tls_identity,
            2_000,
            10_000,
        )
        .expect("signed host invitation");
        let invitation_code =
            encode_invitation_code(&WorkspaceInvitation::TrustedDevice { invitation })
                .expect("trusted invitation code");
        KnownWorkspaceConnection {
            workspace_id,
            display_name: "Pending workspace".to_owned(),
            kind: WorkspaceEntryKind::TrustedDevice,
            invitation_code,
            server_id: None,
            device_id: Some(device_id),
            application_id: None,
            member_card: None,
            personal_workspace_descriptor: None,
            personal_link_id: None,
            local_alias: None,
            cached_role: None,
            cached_role_id: None,
            cached_role_display_name: None,
            public_description: None,
            cached_role_at_unix_ms: None,
            last_diagnostic: None,
        }
    }

    fn sign<T: Serialize>(signing_key: &SigningKeyHandle, domain: &str, claims: &T) -> String {
        let signature = signing_key.sign(
            &SignatureDomain::new(domain).expect("signature domain"),
            &serde_json::to_vec(claims).expect("claims"),
        );
        hex(signature.as_bytes())
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}
