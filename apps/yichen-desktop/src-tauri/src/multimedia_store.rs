use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};
use yichen_identity::IdentityLocalProfile;

use crate::auth::DesktopIdentityState;
use crate::ipc;

pub const LOAD_COMMAND: &str = "multimedia.playlists.load";
pub const SAVE_COMMAND: &str = "multimedia.playlists.save";
const SCHEMA_VERSION: u16 = 1;
const MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_REVISION: u64 = 9_007_199_254_740_991;
static OPERATION: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum PlaylistResourceRef {
    Local {
        #[serde(rename = "resourceId")]
        resource_id: String,
        #[serde(rename = "itemId")]
        item_id: String,
    },
    External {
        #[serde(rename = "providerId")]
        provider_id: String,
        #[serde(rename = "resourceId")]
        resource_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlaylistAvailability {
    Unchecked,
    Available,
    Invalid,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlaylistEntry {
    pub id: String,
    #[serde(rename = "ref")]
    pub resource_ref: PlaylistResourceRef,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_revision: Option<String>,
    pub availability: PlaylistAvailability,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub entries: Vec<PlaylistEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaylistSnapshot {
    pub schema_version: u16,
    pub revision: u64,
    pub playlists: Vec<Playlist>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaylistLoadRequest {
    pub expected_person_id: String,
    pub expected_workspace_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaylistSaveRequest {
    pub expected_person_id: String,
    pub expected_workspace_id: String,
    pub expected_revision: u64,
    pub playlists: Vec<Playlist>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredSnapshot {
    schema_version: u16,
    owner_id: String,
    revision: u64,
    playlists: Vec<Playlist>,
    checksum: String,
}

#[tauri::command]
pub async fn multimedia_playlists_load(
    app: AppHandle,
    request: CommandEnvelope<PlaylistLoadRequest>,
) -> Result<CommandResponseEnvelope<PlaylistSnapshot>, &'static str> {
    validate_envelope(&request, LOAD_COMMAND)?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        check_expected_owner(
            &request.payload.expected_person_id,
            &request.payload.expected_workspace_id,
            &scope.native.owner_person_id,
            &scope.native.personal_workspace_id,
        )?;
        let snapshot = load(&scope.profile)?;
        identity.check_interconnect_scope(&scope)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "multimedia.store_worker_failed")?
}

#[tauri::command]
pub async fn multimedia_playlists_save(
    app: AppHandle,
    request: CommandEnvelope<PlaylistSaveRequest>,
) -> Result<CommandResponseEnvelope<PlaylistSnapshot>, &'static str> {
    validate_envelope(&request, SAVE_COMMAND)?;
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        check_expected_owner(
            &request.payload.expected_person_id,
            &request.payload.expected_workspace_id,
            &scope.native.owner_person_id,
            &scope.native.personal_workspace_id,
        )?;
        let snapshot = save_at(
            &directory(&scope.profile),
            scope.profile.person_id().as_str(),
            request.payload.expected_revision,
            request.payload.playlists,
            || identity.enter_interconnect_commit(&scope),
        )?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "multimedia.store_worker_failed")?
}

fn validate_envelope<T>(request: &CommandEnvelope<T>, command: &str) -> Result<(), &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != command {
        return Err("desktop.invalid_command_name");
    }
    Ok(())
}

pub fn load(profile: &IdentityLocalProfile) -> Result<PlaylistSnapshot, &'static str> {
    let _operation = OPERATION
        .lock()
        .map_err(|_| "multimedia.store_unavailable")?;
    read_slots(&directory(profile), profile.person_id().as_str()).map(|slots| current(&slots))
}

fn check_expected_owner(
    expected_person: &str,
    expected_workspace: &str,
    person: &str,
    workspace: &str,
) -> Result<(), &'static str> {
    if expected_person.is_empty()
        || expected_workspace.is_empty()
        || expected_person != person
        || expected_workspace != workspace
    {
        return Err("multimedia.store_owner_mismatch");
    }
    Ok(())
}

fn directory(profile: &IdentityLocalProfile) -> PathBuf {
    profile
        .paths()
        .identity_directory()
        .join("modules")
        .join("multimedia")
}

fn bounded(value: &str, max: usize, required: bool) -> bool {
    value.chars().count() <= max
        && (!required || !value.trim().is_empty())
        && !value.chars().any(|character| character == '\0')
}

fn identifier(value: &str) -> bool {
    bounded(value, 512, true)
        && !value.contains('/')
        && !value.contains('\\')
        && !value.chars().any(char::is_control)
}

fn validate_playlists(playlists: &[Playlist]) -> Result<(), &'static str> {
    if playlists.len() > 100 {
        return Err("multimedia.playlist_limit");
    }
    let mut playlist_ids = BTreeSet::new();
    let mut total = 0;
    for playlist in playlists {
        total += playlist.entries.len();
        if !identifier(&playlist.id)
            || !playlist_ids.insert(&playlist.id)
            || !bounded(&playlist.name, 80, true)
            || playlist.entries.len() > 1000
            || total > 10000
        {
            return Err("multimedia.playlist_invalid");
        }
        let mut ids = BTreeSet::new();
        let mut refs = BTreeSet::new();
        for entry in &playlist.entries {
            let reference = match &entry.resource_ref {
                PlaylistResourceRef::Local {
                    resource_id,
                    item_id,
                } => {
                    if !identifier(resource_id) || !identifier(item_id) {
                        return Err("multimedia.reference_invalid");
                    }
                    ("local", resource_id, item_id)
                }
                PlaylistResourceRef::External {
                    provider_id,
                    resource_id,
                } => {
                    if !identifier(provider_id) || !identifier(resource_id) {
                        return Err("multimedia.reference_invalid");
                    }
                    ("external", provider_id, resource_id)
                }
            };
            if !identifier(&entry.id)
                || !ids.insert(&entry.id)
                || !refs.insert(reference)
                || !bounded(&entry.title, 300, true)
                || entry
                    .subtitle
                    .as_ref()
                    .is_some_and(|value| !bounded(value, 500, false))
                || entry
                    .resource_revision
                    .as_ref()
                    .is_some_and(|value| !bounded(value, 256, false))
            {
                return Err("multimedia.playlist_invalid");
            }
        }
    }
    Ok(())
}

fn checksum(owner_id: &str, revision: u64, playlists: &[Playlist]) -> Result<String, &'static str> {
    let bytes = serde_json::to_vec(&(SCHEMA_VERSION, owner_id, revision, playlists))
        .map_err(|_| "multimedia.store_invalid")?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

fn unsafe_metadata(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

fn check_directory(directory: &Path, create: bool) -> Result<(), &'static str> {
    let parent = directory.parent().ok_or("multimedia.store_invalid")?;
    for path in [parent, directory] {
        match fs::symlink_metadata(path) {
            Ok(metadata) if !metadata.is_dir() || unsafe_metadata(&metadata) => {
                return Err("multimedia.store_invalid");
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if create {
                    fs::create_dir(path).map_err(|_| "multimedia.store_unavailable")?;
                }
            }
            Err(_) => return Err("multimedia.store_unavailable"),
        }
    }
    Ok(())
}

fn read_slots(
    directory: &Path,
    owner_id: &str,
) -> Result<[Option<PlaylistSnapshot>; 2], &'static str> {
    check_directory(directory, false)?;
    let mut slots = [None, None];
    let mut exists = false;
    for (index, name) in ["playlists-a.json", "playlists-b.json"].iter().enumerate() {
        let path = directory.join(name);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err("multimedia.store_unavailable"),
        };
        exists = true;
        if unsafe_metadata(&metadata) || !metadata.is_file() || metadata.len() > MAX_BYTES {
            return Err("multimedia.store_invalid");
        }
        let bytes = fs::read(path).map_err(|_| "multimedia.store_unavailable")?;
        let value: serde_json::Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) => continue,
        };
        // A newer slot must block both reads and writes, never silently fall back to the older slot.
        if value
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            .is_some_and(|version| version > u64::from(SCHEMA_VERSION))
        {
            return Err("multimedia.store_future_version");
        }
        let stored: StoredSnapshot = match serde_json::from_value(value) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if stored.owner_id != owner_id {
            return Err("multimedia.store_owner_mismatch");
        }
        if stored.schema_version != SCHEMA_VERSION
            || stored.revision == 0
            || stored.revision > MAX_REVISION
            || validate_playlists(&stored.playlists).is_err()
            || checksum(owner_id, stored.revision, &stored.playlists)? != stored.checksum
        {
            continue;
        }
        slots[index] = Some(PlaylistSnapshot {
            schema_version: SCHEMA_VERSION,
            revision: stored.revision,
            playlists: stored.playlists,
        });
    }
    if exists && slots.iter().all(Option::is_none) {
        return Err("multimedia.store_invalid");
    }
    if let [Some(left), Some(right)] = &slots {
        if left.revision == right.revision && left != right {
            return Err("multimedia.store_invalid");
        }
    }
    Ok(slots)
}

fn current(slots: &[Option<PlaylistSnapshot>; 2]) -> PlaylistSnapshot {
    slots
        .iter()
        .flatten()
        .max_by_key(|snapshot| snapshot.revision)
        .cloned()
        .unwrap_or(PlaylistSnapshot {
            schema_version: SCHEMA_VERSION,
            revision: 0,
            playlists: Vec::new(),
        })
}

fn save_at<G>(
    directory: &Path,
    owner_id: &str,
    expected_revision: u64,
    playlists: Vec<Playlist>,
    before_commit: impl FnOnce() -> Result<G, &'static str>,
) -> Result<PlaylistSnapshot, &'static str> {
    let _operation = OPERATION
        .lock()
        .map_err(|_| "multimedia.store_unavailable")?;
    validate_playlists(&playlists)?;
    let slots = read_slots(directory, owner_id)?;
    let previous = current(&slots);
    if expected_revision != previous.revision {
        return Err("multimedia.revision_conflict");
    }
    let revision = previous
        .revision
        .checked_add(1)
        .filter(|revision| *revision <= MAX_REVISION)
        .ok_or("multimedia.revision_exhausted")?;
    let stored = StoredSnapshot {
        schema_version: SCHEMA_VERSION,
        owner_id: owner_id.to_owned(),
        revision,
        checksum: checksum(owner_id, revision, &playlists)?,
        playlists: playlists.clone(),
    };
    let bytes = serde_json::to_vec(&stored).map_err(|_| "multimedia.store_invalid")?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("multimedia.store_too_large");
    }
    check_directory(directory, true)?;
    let target = if slots[0].as_ref().map_or(0, |slot| slot.revision)
        <= slots[1].as_ref().map_or(0, |slot| slot.revision)
    {
        directory.join("playlists-a.json")
    } else {
        directory.join("playlists-b.json")
    };
    let next = directory.join(format!("playlists-next-{}.json", ipc::random_hex(8)?));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&next)
        .map_err(|_| "multimedia.store_unavailable")?;
    let write = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if write.is_err() {
        let _ = fs::remove_file(&next);
        return Err("multimedia.store_unavailable");
    }
    let commit = (|| {
        let _guard = before_commit()?;
        match fs::symlink_metadata(&target) {
            Ok(metadata) if unsafe_metadata(&metadata) || !metadata.is_file() => {
                return Err("multimedia.store_invalid");
            }
            Ok(_) => fs::remove_file(&target).map_err(|_| "multimedia.store_unavailable")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("multimedia.store_unavailable"),
        }
        // Only the older slot is replaced; the last accepted slot survives an interrupted publish.
        fs::rename(&next, &target).map_err(|_| "multimedia.store_unavailable")
    })();
    if commit.is_err() {
        let _ = fs::remove_file(next);
    }
    commit?;
    Ok(PlaylistSnapshot {
        schema_version: SCHEMA_VERSION,
        revision,
        playlists,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "yichen-multimedia-{}",
                ipc::random_hex(12).unwrap()
            ));
            fs::create_dir_all(&root).unwrap();
            Self(root.join("modules").join("multimedia"))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0.parent().unwrap().parent().unwrap());
        }
    }
    fn playlists() -> Vec<Playlist> {
        vec![Playlist {
            id: "list-1".into(),
            name: "Music".into(),
            entries: vec![PlaylistEntry {
                id: "entry-1".into(),
                resource_ref: PlaylistResourceRef::Local {
                    resource_id: "resource-1".into(),
                    item_id: "item-1".into(),
                },
                title: "Track".into(),
                subtitle: None,
                resource_revision: Some("revision-1".into()),
                availability: PlaylistAvailability::Unchecked,
            }],
        }]
    }
    #[test]
    fn round_trip_and_stale_cas_preserve_the_current_snapshot() {
        let fixture = Fixture::new();
        assert_eq!(
            current(&read_slots(&fixture.0, "owner-1").unwrap()).revision,
            0
        );
        let accepted = save_at(&fixture.0, "owner-1", 0, playlists(), || Ok(())).unwrap();
        assert_eq!(accepted.revision, 1);
        assert_eq!(
            save_at(&fixture.0, "owner-1", 0, Vec::new(), || Ok(())),
            Err("multimedia.revision_conflict")
        );
        assert_eq!(
            current(&read_slots(&fixture.0, "owner-1").unwrap()),
            accepted
        );
    }
    #[test]
    fn malformed_latest_slot_recovers_the_last_complete_snapshot() {
        let fixture = Fixture::new();
        let first = save_at(&fixture.0, "owner-1", 0, playlists(), || Ok(())).unwrap();
        save_at(&fixture.0, "owner-1", 1, Vec::new(), || Ok(())).unwrap();
        fs::write(fixture.0.join("playlists-b.json"), b"partial").unwrap();
        assert_eq!(current(&read_slots(&fixture.0, "owner-1").unwrap()), first);
    }
    #[test]
    fn future_version_blocks_fallback_and_writes() {
        let fixture = Fixture::new();
        save_at(&fixture.0, "owner-1", 0, playlists(), || Ok(())).unwrap();
        fs::write(
            fixture.0.join("playlists-b.json"),
            br#"{"schema_version":99}"#,
        )
        .unwrap();
        assert_eq!(
            read_slots(&fixture.0, "owner-1").unwrap_err(),
            "multimedia.store_future_version"
        );
        assert_eq!(
            save_at(&fixture.0, "owner-1", 1, Vec::new(), || Ok(())),
            Err("multimedia.store_future_version")
        );
    }
    #[test]
    fn different_owner_and_modified_checksum_fail_closed() {
        let fixture = Fixture::new();
        save_at(&fixture.0, "owner-1", 0, playlists(), || Ok(())).unwrap();
        assert_eq!(
            read_slots(&fixture.0, "owner-2").unwrap_err(),
            "multimedia.store_owner_mismatch"
        );
        let path = fixture.0.join("playlists-a.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        value["playlists"][0]["name"] = "Modified".into();
        fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(
            read_slots(&fixture.0, "owner-1").unwrap_err(),
            "multimedia.store_invalid"
        );
    }
    #[test]
    fn revoked_scope_cannot_publish_and_keeps_the_previous_slot() {
        let fixture = Fixture::new();
        let first = save_at(&fixture.0, "owner-1", 0, playlists(), || Ok(())).unwrap();
        assert_eq!(
            save_at(&fixture.0, "owner-1", 1, Vec::new(), || Err::<(), _>(
                "remote.request_context_changed"
            )),
            Err("remote.request_context_changed")
        );
        assert_eq!(current(&read_slots(&fixture.0, "owner-1").unwrap()), first);
    }
    #[test]
    fn preview_paths_and_unknown_payload_are_not_playlist_facts() {
        assert!(
            serde_json::from_value::<PlaylistResourceRef>(
                serde_json::json!({"kind":"preview","id":"demo"})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<PlaylistSaveRequest>(
                serde_json::json!({"expected_revision":0,"playlists":[],"note":"private"})
            )
            .is_err()
        );
        let mut candidate = playlists();
        candidate[0].entries[0].resource_ref = PlaylistResourceRef::Local {
            resource_id: "../outside".into(),
            item_id: "item".into(),
        };
        assert_eq!(
            validate_playlists(&candidate),
            Err("multimedia.reference_invalid")
        );
    }

    #[test]
    fn cold_owner_load_and_revision_colliding_save_are_rejected_before_storage() {
        let fixture = Fixture::new();
        let first = save_at(&fixture.0, "owner-1", 0, playlists(), || Ok(())).unwrap();
        for (person, workspace) in [("owner-2", "workspace-2"), ("owner-1", "workspace-2")] {
            let rejected = check_expected_owner("owner-1", "workspace-1", person, workspace)
                .and_then(|()| save_at(&fixture.0, person, 1, Vec::new(), || Ok(())));
            assert_eq!(rejected, Err("multimedia.store_owner_mismatch"));
        }
        assert_eq!(current(&read_slots(&fixture.0, "owner-1").unwrap()), first);
        assert!(serde_json::from_value::<PlaylistLoadRequest>(serde_json::json!({})).is_err());
        assert!(
            serde_json::from_value::<PlaylistSaveRequest>(
                serde_json::json!({"expected_revision":1,"playlists":[]})
            )
            .is_err()
        );
        assert_eq!(
            check_expected_owner("owner-1", "workspace-1", "owner-1", "workspace-1"),
            Ok(())
        );
    }
}
