use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use yichen_identity::{
    IdentityLocalProfile, ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreErrorKind,
    SecretBytes,
};
use yichen_platform_windows::WindowsProtectedSecretStore;

const SCHEMA_VERSION: u16 = 1;
const MAX_PREFERENCE_BYTES: u64 = 16 * 1024;

pub const DEFAULT_PERSONAL_WORKSPACE_NAME: &str = "本机个人工作区";
static WORKSPACE_NAME_OPERATION: std::sync::Mutex<()> = std::sync::Mutex::new(());
static SERVER_CAPACITY_OPERATION: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceNamePreference {
    schema_version: u16,
    owner_id: String,
    generation: u64,
    display_name: String,
}

pub struct PersonalWorkspaceNameStore;

impl PersonalWorkspaceNameStore {
    pub fn load(profile: &IdentityLocalProfile) -> Result<String, &'static str> {
        let directory = personal_directory(profile)?;
        let slots = name_slots(&directory, profile.person_id().as_str())?;
        Ok(slots
            .into_iter()
            .flatten()
            .max_by_key(|slot| slot.generation)
            .map_or_else(
                || DEFAULT_PERSONAL_WORKSPACE_NAME.to_owned(),
                |slot| slot.display_name,
            ))
    }

    pub fn save(profile: &IdentityLocalProfile, display_name: &str) -> Result<(), &'static str> {
        let _operation = WORKSPACE_NAME_OPERATION
            .lock()
            .map_err(|_| "workspace.name_store_unavailable")?;
        yichen_contracts::PersonalWorkspaceNameSetRequest {
            display_name: display_name.to_owned(),
        }
        .validate()
        .map_err(|_| "workspace.name_invalid")?;
        let directory = personal_directory(profile)?;
        let slots = name_slots(&directory, profile.person_id().as_str())?;
        let generations = slots.map(|slot| slot.map_or(0, |slot| slot.generation));
        let generation = generations[0]
            .max(generations[1])
            .checked_add(1)
            .ok_or("workspace.name_store_invalid")?;
        let target = if generations[0] <= generations[1] {
            "personal-name-a.json"
        } else {
            "personal-name-b.json"
        };
        let bytes = serde_json::to_vec(&WorkspaceNamePreference {
            schema_version: SCHEMA_VERSION,
            owner_id: profile.person_id().as_str().to_owned(),
            generation,
            display_name: display_name.to_owned(),
        })
        .map_err(|_| "workspace.name_store_invalid")?;
        fs::create_dir_all(&directory).map_err(|_| "workspace.name_store_unavailable")?;
        let path = directory.join(target);
        if fs::symlink_metadata(&path)
            .is_ok_and(|metadata| metadata.file_type().is_symlink() || !metadata.is_file())
        {
            return Err("workspace.name_store_invalid");
        }
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(path)
            .map_err(|_| "workspace.name_store_unavailable")?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| "workspace.name_store_unavailable")
    }
}

fn name_slots(
    directory: &Path,
    owner_id: &str,
) -> Result<[Option<WorkspaceNamePreference>; 2], &'static str> {
    let mut exists = false;
    let mut slots = [None, None];
    for (index, name) in ["personal-name-a.json", "personal-name-b.json"]
        .iter()
        .enumerate()
    {
        let path = directory.join(name);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(value) => value,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err("workspace.name_store_unavailable"),
        };
        exists = true;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.len() > MAX_PREFERENCE_BYTES
        {
            continue;
        }
        let bytes = fs::read(path).map_err(|_| "workspace.name_store_unavailable")?;
        let Ok(slot) = serde_json::from_slice::<WorkspaceNamePreference>(&bytes) else {
            continue;
        };
        if slot.schema_version != SCHEMA_VERSION
            || slot.owner_id != owner_id
            || slot.generation == 0
            || (yichen_contracts::PersonalWorkspaceNameSetRequest {
                display_name: slot.display_name.clone(),
            })
            .validate()
            .is_err()
        {
            continue;
        }
        slots[index] = Some(slot);
    }
    if exists && slots.iter().all(Option::is_none) {
        return Err("workspace.name_store_invalid");
    }
    Ok(slots)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListenerPreference {
    schema_version: u16,
    owner_id: String,
    generation: u64,
    enabled: bool,
}

pub struct PersonalHostingPreferenceStore;

impl PersonalHostingPreferenceStore {
    pub fn load(profile: &IdentityLocalProfile) -> Result<bool, &'static str> {
        let directory = personal_directory(profile)?;
        load_slots(
            &directory.join("personal-hosting-a.json"),
            &directory.join("personal-hosting-b.json"),
            profile.person_id().as_str(),
        )
    }

    pub fn save(profile: &IdentityLocalProfile, enabled: bool) -> Result<(), &'static str> {
        let directory = personal_directory(profile)?;
        save_slots(
            &directory.join("personal-hosting-a.json"),
            &directory.join("personal-hosting-b.json"),
            profile.person_id().as_str(),
            enabled,
        )
    }
}

pub struct ServerListenerPreferenceStore;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerCapacityPreference {
    schema_version: u16,
    owner_id: String,
    generation: u64,
    capacity: u16,
}

pub struct PersonalBeichenPreferenceStore;

impl PersonalBeichenPreferenceStore {
    pub fn load(profile: &IdentityLocalProfile) -> Result<bool, &'static str> {
        let directory = personal_directory(profile)?;
        load_slots(
            &directory.join("personal-beichen-a.json"),
            &directory.join("personal-beichen-b.json"),
            profile.person_id().as_str(),
        )
    }

    pub fn save(profile: &IdentityLocalProfile, enabled: bool) -> Result<(), &'static str> {
        let directory = personal_directory(profile)?;
        save_slots(
            &directory.join("personal-beichen-a.json"),
            &directory.join("personal-beichen-b.json"),
            profile.person_id().as_str(),
            enabled,
        )
    }
}

impl ServerListenerPreferenceStore {
    pub fn load_capacity(server_root: &Path, workspace_id: &str) -> Result<u16, &'static str> {
        Ok(server_capacity_slots(server_root, workspace_id)?
            .into_iter()
            .flatten()
            .max_by_key(|slot| slot.generation)
            .map_or(yichen_contracts::SERVER_LISTENER_DEFAULT_CAPACITY, |slot| {
                slot.capacity
            }))
    }

    /// Serializes only capacity configuration; admission and metric reads never take this lock.
    pub fn save_capacity_and_apply(
        server_root: &Path,
        workspace_id: &str,
        capacity: u16,
        apply: impl FnOnce(u16) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let _operation = SERVER_CAPACITY_OPERATION
            .lock()
            .map_err(|_| "server.listener_capacity_preference_unavailable")?;
        yichen_contracts::ServerListenerCapacitySetRequest { capacity }
            .validate()
            .map_err(|_| "server.listener_capacity_invalid")?;
        let slots = server_capacity_slots(server_root, workspace_id)?;
        let generations = slots.map(|slot| slot.map_or(0, |slot| slot.generation));
        let generation = generations[0]
            .max(generations[1])
            .checked_add(1)
            .ok_or("server.listener_capacity_preference_invalid")?;
        let target = server_root.join(if generations[0] <= generations[1] {
            "listener-capacity-a.json"
        } else {
            "listener-capacity-b.json"
        });
        if fs::symlink_metadata(&target).is_ok_and(|metadata| !capacity_file_is_regular(&metadata))
        {
            return Err("server.listener_capacity_preference_invalid");
        }
        let bytes = serde_json::to_vec(&ServerCapacityPreference {
            schema_version: SCHEMA_VERSION,
            owner_id: workspace_id.to_owned(),
            generation,
            capacity,
        })
        .map_err(|_| "server.listener_capacity_preference_invalid")?;
        fs::create_dir_all(server_root)
            .map_err(|_| "server.listener_capacity_preference_unavailable")?;
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(0x0020_0000);
        }
        let mut file = options
            .open(target)
            .map_err(|_| "server.listener_capacity_preference_unavailable")?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| "server.listener_capacity_preference_unavailable")?;
        apply(capacity)
    }

    pub fn restore_capacity_and_apply(
        server_root: &Path,
        workspace_id: &str,
        apply: impl FnOnce(u16) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let _operation = SERVER_CAPACITY_OPERATION
            .lock()
            .map_err(|_| "server.listener_capacity_preference_unavailable")?;
        apply(Self::load_capacity(server_root, workspace_id)?)
    }

    pub fn load(server_root: &Path, workspace_id: &str) -> Result<bool, &'static str> {
        load_slots(
            &server_root.join("listener-preference-a.json"),
            &server_root.join("listener-preference-b.json"),
            workspace_id,
        )
    }

    pub fn save(server_root: &Path, workspace_id: &str, enabled: bool) -> Result<(), &'static str> {
        save_slots(
            &server_root.join("listener-preference-a.json"),
            &server_root.join("listener-preference-b.json"),
            workspace_id,
            enabled,
        )
    }
}

fn server_capacity_slots(
    server_root: &Path,
    workspace_id: &str,
) -> Result<[Option<ServerCapacityPreference>; 2], &'static str> {
    if workspace_id.is_empty()
        || workspace_id.len() > 128
        || !workspace_id.is_ascii()
        || workspace_id
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err("server.listener_capacity_preference_invalid");
    }
    let mut slots = [None, None];
    let mut exists = false;
    for (index, name) in ["listener-capacity-a.json", "listener-capacity-b.json"]
        .iter()
        .enumerate()
    {
        let path = server_root.join(name);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err("server.listener_capacity_preference_unavailable"),
        };
        exists = true;
        if !capacity_file_is_regular(&metadata)
            || metadata.len() == 0
            || metadata.len() > MAX_PREFERENCE_BYTES
        {
            continue;
        }
        let bytes =
            fs::read(path).map_err(|_| "server.listener_capacity_preference_unavailable")?;
        let Ok(slot) = serde_json::from_slice::<ServerCapacityPreference>(&bytes) else {
            continue;
        };
        if slot.schema_version != SCHEMA_VERSION
            || slot.owner_id != workspace_id
            || slot.generation == 0
            || (yichen_contracts::ServerListenerCapacitySetRequest {
                capacity: slot.capacity,
            })
            .validate()
            .is_err()
        {
            continue;
        }
        slots[index] = Some(slot);
    }
    if exists && slots.iter().all(Option::is_none) {
        return Err("server.listener_capacity_preference_invalid");
    }
    Ok(slots)
}

fn capacity_file_is_regular(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    metadata.is_file() && !metadata.file_type().is_symlink()
}

pub struct PersonalJoinPasswordStore;

impl PersonalJoinPasswordStore {
    pub fn configured(profile: &IdentityLocalProfile) -> Result<bool, &'static str> {
        Ok(Self::load(profile)?.is_some())
    }

    pub fn load(profile: &IdentityLocalProfile) -> Result<Option<SecretBytes>, &'static str> {
        load_protected_secret(&personal_password_ref(profile)?)
    }

    pub fn set(profile: &IdentityLocalProfile, password: &SecretBytes) -> Result<(), &'static str> {
        replace_protected_secret(&personal_password_ref(profile)?, password)
    }

    pub fn disable(profile: &IdentityLocalProfile) -> Result<bool, &'static str> {
        delete_protected_secret(&personal_password_ref(profile)?)
    }
}

pub struct WorkspaceJoinPasswordStore;

impl WorkspaceJoinPasswordStore {
    pub fn load(
        profile: &IdentityLocalProfile,
        workspace_id: &str,
    ) -> Result<Option<SecretBytes>, &'static str> {
        load_protected_secret(&workspace_password_ref(profile, workspace_id)?)
    }

    pub fn set(
        profile: &IdentityLocalProfile,
        workspace_id: &str,
        password: &SecretBytes,
    ) -> Result<(), &'static str> {
        replace_protected_secret(&workspace_password_ref(profile, workspace_id)?, password)
    }

    pub fn delete(
        profile: &IdentityLocalProfile,
        workspace_id: &str,
    ) -> Result<bool, &'static str> {
        delete_protected_secret(&workspace_password_ref(profile, workspace_id)?)
    }
}

fn personal_password_ref(
    profile: &IdentityLocalProfile,
) -> Result<ProtectedSecretRef, &'static str> {
    ProtectedSecretRef::new(format!(
        "personaljoinpassword.{}",
        profile.person_id().as_str()
    ))
    .map_err(|_| "interconnect.join_password_invalid")
}

fn workspace_password_ref(
    profile: &IdentityLocalProfile,
    workspace_id: &str,
) -> Result<ProtectedSecretRef, &'static str> {
    if workspace_id.is_empty()
        || workspace_id.len() > 128
        || !workspace_id.is_ascii()
        || workspace_id
            .bytes()
            .any(|byte| !(byte.is_ascii_lowercase() || byte.is_ascii_digit()))
    {
        return Err("workspace.join_password_invalid");
    }
    ProtectedSecretRef::new(format!(
        "workspacejoinpassword.{}.{}",
        profile.person_id().as_str(),
        workspace_id
    ))
    .map_err(|_| "workspace.join_password_invalid")
}

fn load_protected_secret(
    reference: &ProtectedSecretRef,
) -> Result<Option<SecretBytes>, &'static str> {
    match WindowsProtectedSecretStore::new().load(reference) {
        Ok(secret) => Ok(Some(secret)),
        Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => Ok(None),
        Err(_) => Err("interconnect.join_password_store_unavailable"),
    }
}

fn replace_protected_secret(
    reference: &ProtectedSecretRef,
    password: &SecretBytes,
) -> Result<(), &'static str> {
    let store = WindowsProtectedSecretStore::new();
    let previous = match store.load(reference) {
        Ok(secret) => Some(secret),
        Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => None,
        Err(_) => return Err("interconnect.join_password_store_unavailable"),
    };
    if previous.is_some() {
        store
            .delete(reference)
            .map_err(|_| "interconnect.join_password_store_unavailable")?;
    }
    if store.store_new(reference, password).is_ok() {
        return Ok(());
    }
    if let Some(previous) = previous {
        let _ = store.store_new(reference, &previous);
    }
    Err("interconnect.join_password_store_unavailable")
}

fn delete_protected_secret(reference: &ProtectedSecretRef) -> Result<bool, &'static str> {
    match WindowsProtectedSecretStore::new().delete(reference) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => Ok(false),
        Err(_) => Err("interconnect.join_password_store_unavailable"),
    }
}

fn personal_directory(profile: &IdentityLocalProfile) -> Result<PathBuf, &'static str> {
    let root = profile.paths().identity_directory();
    let directory = root.join("interconnect");
    if !directory.starts_with(root) {
        return Err("interconnect.preference_invalid");
    }
    Ok(directory)
}

fn load_slots(path_a: &Path, path_b: &Path, owner_id: &str) -> Result<bool, &'static str> {
    let a = read_slot(path_a, owner_id);
    let b = read_slot(path_b, owner_id);
    let selected = match (a, b) {
        (Some(a), Some(b)) if a.generation >= b.generation => Some(a),
        (Some(_), Some(b)) => Some(b),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    };
    Ok(selected.is_some_and(|value| value.enabled))
}

fn save_slots(
    path_a: &Path,
    path_b: &Path,
    owner_id: &str,
    enabled: bool,
) -> Result<(), &'static str> {
    if owner_id.is_empty() || owner_id.len() > 128 || owner_id.chars().any(char::is_control) {
        return Err("interconnect.preference_invalid");
    }
    let a_generation = read_slot(path_a, owner_id)
        .map(|value| value.generation)
        .unwrap_or(0);
    let b_generation = read_slot(path_b, owner_id)
        .map(|value| value.generation)
        .unwrap_or(0);
    let target = if a_generation <= b_generation {
        path_a
    } else {
        path_b
    };
    let generation = a_generation.max(b_generation).saturating_add(1);
    let wire = ListenerPreference {
        schema_version: SCHEMA_VERSION,
        owner_id: owner_id.to_owned(),
        generation,
        enabled,
    };
    let bytes = serde_json::to_vec(&wire).map_err(|_| "interconnect.preference_invalid")?;
    if bytes.len() > MAX_PREFERENCE_BYTES as usize {
        return Err("interconnect.preference_invalid");
    }
    let directory = target.parent().ok_or("interconnect.preference_invalid")?;
    fs::create_dir_all(directory).map_err(|_| "interconnect.preference_unavailable")?;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(target)
        .map_err(|_| "interconnect.preference_unavailable")?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| "interconnect.preference_unavailable")
}

fn read_slot(path: &Path, owner_id: &str) -> Option<ListenerPreference> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_PREFERENCE_BYTES {
        return None;
    }
    let value = serde_json::from_slice::<ListenerPreference>(&fs::read(path).ok()?).ok()?;
    if value.schema_version != SCHEMA_VERSION || value.owner_id != owner_id || value.generation == 0
    {
        return None;
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_listener_capacity_preferences_are_workspace_bound_and_torn_write_safe() {
        let root = std::env::temp_dir().join(format!(
            "yichen-server-capacity-{}",
            crate::ipc::random_hex(8).expect("nonce")
        ));
        fs::create_dir(&root).expect("fixture");
        assert_eq!(
            ServerListenerPreferenceStore::load_capacity(&root, "server-workspace")
                .expect("default"),
            32
        );
        let applied = std::sync::atomic::AtomicUsize::new(0);
        ServerListenerPreferenceStore::save_capacity_and_apply(
            &root,
            "server-workspace",
            64,
            |value| {
                applied.store(usize::from(value), std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
        )
        .expect("save and hot apply");
        assert_eq!(applied.load(std::sync::atomic::Ordering::SeqCst), 64);
        ServerListenerPreferenceStore::save(&root, "server-workspace", false)
            .expect("enabled preference separate");
        assert_eq!(
            ServerListenerPreferenceStore::load_capacity(&root, "server-workspace")
                .expect("reloaded"),
            64
        );
        fs::write(root.join("listener-capacity-b.json"), b"{").expect("torn newer slot");
        ServerListenerPreferenceStore::restore_capacity_and_apply(
            &root,
            "server-workspace",
            |value| {
                applied.store(usize::from(value), std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
        )
        .expect("fallback and apply");
        assert_eq!(applied.load(std::sync::atomic::Ordering::SeqCst), 64);
        assert!(ServerListenerPreferenceStore::load_capacity(&root, "another-workspace").is_err());
        assert!(
            ServerListenerPreferenceStore::save_capacity_and_apply(
                &root,
                "server-workspace",
                0,
                |_| panic!("invalid capacity cannot apply")
            )
            .is_err()
        );
        ServerListenerPreferenceStore::save_capacity_and_apply(
            &root,
            "server-workspace",
            1,
            |_| Ok(()),
        )
        .expect("replace torn slot");
        assert_eq!(
            ServerListenerPreferenceStore::load_capacity(&root, "server-workspace")
                .expect("lower setting survives restart"),
            1
        );
        assert!(
            !ServerListenerPreferenceStore::load(&root, "server-workspace")
                .expect("does not change enablement")
        );
        fs::remove_dir_all(root).expect("remove named capacity fixture");
    }

    #[test]
    fn server_listener_capacity_concurrent_persistence_and_apply_cannot_reorder() {
        let root = std::env::temp_dir().join(format!(
            "yichen-server-capacity-order-{}",
            crate::ipc::random_hex(8).expect("nonce")
        ));
        fs::create_dir(&root).expect("fixture");
        let applied = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(32));
        let workers = (1..=12)
            .map(|capacity| {
                let root = root.clone();
                let applied = std::sync::Arc::clone(&applied);
                std::thread::spawn(move || {
                    ServerListenerPreferenceStore::save_capacity_and_apply(
                        &root,
                        "server-workspace",
                        capacity,
                        |value| {
                            applied.store(usize::from(value), std::sync::atomic::Ordering::SeqCst);
                            Ok(())
                        },
                    )
                    .expect("serialized capacity save and apply");
                })
            })
            .collect::<Vec<_>>();
        for worker in workers {
            worker.join().expect("worker");
        }
        assert_eq!(
            usize::from(
                ServerListenerPreferenceStore::load_capacity(&root, "server-workspace")
                    .expect("final persisted setting")
            ),
            applied.load(std::sync::atomic::Ordering::SeqCst)
        );
        fs::remove_dir_all(root).expect("remove named capacity-order fixture");
    }

    #[test]
    fn server_listener_capacity_preferences_fail_closed_on_unsafe_or_out_of_range_files() {
        let root = std::env::temp_dir().join(format!(
            "yichen-server-capacity-invalid-{}",
            crate::ipc::random_hex(8).expect("nonce")
        ));
        fs::create_dir(&root).expect("fixture");
        let a = root.join("listener-capacity-a.json");
        fs::create_dir(&a).expect("invalid file is a directory");
        assert!(ServerListenerPreferenceStore::load_capacity(&root, "server-workspace").is_err());
        assert!(
            ServerListenerPreferenceStore::save_capacity_and_apply(
                &root,
                "server-workspace",
                32,
                |_| panic!("unsafe file cannot apply")
            )
            .is_err()
        );
        fs::remove_dir(&a).expect("remove fixture child directory");
        fs::write(
            &a,
            serde_json::to_vec(&ServerCapacityPreference {
                schema_version: SCHEMA_VERSION,
                owner_id: "server-workspace".into(),
                generation: 1,
                capacity: 129,
            })
            .expect("invalid slot"),
        )
        .expect("write invalid slot");
        assert!(ServerListenerPreferenceStore::load_capacity(&root, "server-workspace").is_err());
        fs::remove_dir_all(root).expect("remove named invalid-capacity fixture");
    }

    #[test]
    fn workspace_name_reload_is_owner_bound_and_tolerates_one_torn_slot() {
        let root = std::env::temp_dir().join(format!(
            "yichen-workspace-name-{}",
            crate::ipc::random_hex(8).expect("nonce")
        ));
        fs::create_dir(&root).expect("root");
        let a = root.join("personal-name-a.json");
        let b = root.join("personal-name-b.json");
        assert!(
            name_slots(&root, "owner")
                .expect("default")
                .iter()
                .all(Option::is_none)
        );
        let bytes = serde_json::to_vec(&WorkspaceNamePreference {
            schema_version: SCHEMA_VERSION,
            owner_id: "owner".into(),
            generation: 2,
            display_name: "Research workspace".into(),
        })
        .expect("name");
        fs::write(&a, bytes).expect("save");
        fs::write(&b, b"{").expect("torn write");
        let loaded = name_slots(&root, "owner").expect("previous intact");
        assert_eq!(
            loaded[0].as_ref().expect("name").display_name,
            "Research workspace"
        );
        assert_eq!(
            name_slots(&root, "other").err(),
            Some("workspace.name_store_invalid")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn corrupt_newer_slot_falls_back_to_last_complete_preference() {
        let root = std::env::temp_dir().join(format!(
            "yichen-interconnect-preference-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("root");
        let a = root.join("a.json");
        let b = root.join("b.json");
        save_slots(&a, &b, "owner", true).expect("first save");
        fs::write(&b, b"{").expect("corrupt slot");
        assert!(load_slots(&a, &b, "owner").expect("fallback"));
        fs::remove_dir_all(root).expect("cleanup");
    }
}
