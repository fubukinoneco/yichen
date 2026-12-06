use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use yichen_contracts::{ComponentCatalogBinding, ComponentTrustLevel};

use crate::component_instance_persistence::ComponentInstanceMetadataStore;
use crate::ipc::random_hex;

pub(crate) const LIST_COMMAND: &str = "component.activation.list";
pub(crate) const SET_COMMAND: &str = "component.activation.set";
const ACTIVATION_FILE_NAME: &str = "activation-v1.json";
const ACTIVATION_SCHEMA_VERSION: u16 = 1;
const MAX_SETTINGS_BYTES: u64 = 262_144;
const MAX_COMPONENTS: usize = 1024;
const MAX_REVISION: u64 = 9_007_199_254_740_991;
const UNAVAILABLE: &str = "component.activation_state_unavailable";
const INVALID: &str = "component.activation_state_invalid";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentActivationListRequest {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentActivationSetRequest {
    pub(crate) component_id: String,
    pub(crate) catalog: ComponentCatalogBinding,
    pub(crate) expected_revision: u64,
    pub(crate) enabled: bool,
}

#[derive(Serialize)]
pub(crate) struct ComponentActivationProjection {
    pub(crate) catalog: ComponentCatalogBinding,
    pub(crate) revision: u64,
    pub(crate) components: Vec<ComponentActivationItem>,
}

#[derive(Serialize)]
pub(crate) struct ComponentActivationItem {
    pub(crate) component_id: String,
    pub(crate) component_version: String,
    pub(crate) display_name: String,
    pub(crate) provider_id: String,
    pub(crate) trust_level: ComponentTrustLevel,
    pub(crate) desired_enabled: bool,
    pub(crate) effective_enabled: bool,
    pub(crate) reason: Option<&'static str>,
}

#[derive(Clone, Default)]
pub(crate) struct ComponentActivation {
    state: Arc<Mutex<ActivationState>>,
}

#[derive(Default)]
struct ActivationState {
    storage: Option<ComponentInstanceMetadataStore>,
    transient: BTreeMap<String, ComponentActivationSnapshot>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentActivationSnapshot {
    schema_version: u16,
    person_id: String,
    pub(crate) revision: u64,
    entries: Vec<ComponentActivationEntry>,
}

#[derive(Clone, Copy)]
pub(crate) struct ComponentActivationDecision {
    pub(crate) enabled: bool,
    pub(crate) generation: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ComponentActivationEntry {
    component_id: String,
    enabled: bool,
    generation: u64,
}

impl ComponentActivation {
    pub(crate) fn persistent(storage: ComponentInstanceMetadataStore) -> Self {
        Self {
            state: Arc::new(Mutex::new(ActivationState {
                storage: Some(storage),
                transient: BTreeMap::new(),
            })),
        }
    }

    pub(crate) fn with_snapshot<T>(
        &self,
        person_id: &str,
        operation: impl FnOnce(&ComponentActivationSnapshot) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        if let Some(storage) = &state.storage {
            let snapshot = read_snapshot(storage, person_id)?;
            return operation(&snapshot);
        }
        match state.transient.get(person_id) {
            Some(snapshot) => operation(snapshot),
            None => operation(&ComponentActivationSnapshot::empty(person_id)),
        }
    }

    pub(crate) fn require_enabled(
        &self,
        person_id: &str,
        component_id: &str,
    ) -> Result<u64, &'static str> {
        self.with_snapshot(person_id, |snapshot| snapshot.require_enabled(component_id))
    }

    pub(crate) fn set<G>(
        &self,
        person_id: &str,
        component_id: &str,
        expected_revision: u64,
        enabled: bool,
        enter_commit: impl FnOnce() -> Result<G, &'static str>,
    ) -> Result<(), &'static str> {
        let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        if let Some(storage) = &state.storage {
            let mut snapshot = read_snapshot(storage, person_id)?;
            if snapshot.set_entry(component_id, expected_revision, enabled)? {
                publish_snapshot(storage, &snapshot, enter_commit)?;
            } else {
                let _commit = enter_commit()?;
            }
        } else {
            let _commit = enter_commit()?;
            state.transient.entry(person_id.to_owned())
                .or_insert_with(|| ComponentActivationSnapshot::empty(person_id))
                .set_entry(component_id, expected_revision, enabled)?;
        }
        Ok(())
    }
}

impl ComponentActivationSnapshot {
    fn empty(person_id: &str) -> Self {
        Self {
            schema_version: ACTIVATION_SCHEMA_VERSION,
            person_id: person_id.to_owned(),
            revision: 0,
            entries: Vec::new(),
        }
    }

    pub(crate) fn decision(&self, component_id: &str) -> ComponentActivationDecision {
        let entry = self.entries.binary_search_by(|item| item.component_id.as_str().cmp(component_id))
            .ok().map(|index| &self.entries[index]);
        ComponentActivationDecision {
            enabled: entry.is_none_or(|entry| entry.enabled),
            generation: entry.map_or(0, |entry| entry.generation),
        }
    }

    pub(crate) fn require_enabled(&self, component_id: &str) -> Result<u64, &'static str> {
        let decision = self.decision(component_id);
        decision.enabled.then_some(decision.generation).ok_or("component.disabled_by_user")
    }

    fn set_entry(
        &mut self, component_id: &str, expected_revision: u64, enabled: bool,
    ) -> Result<bool, &'static str> {
        if self.revision != expected_revision {
            return Err("component.activation_revision_conflict");
        }
        if !valid_component_id(component_id) {
            return Err("component.activation_request_invalid");
        }
        if self.decision(component_id).enabled == enabled {
            return Ok(false);
        }
        let generation = self.revision.checked_add(1).filter(|value| *value <= MAX_REVISION)
            .ok_or("component.activation_revision_exhausted")?;
        let entry = ComponentActivationEntry { component_id: component_id.to_owned(), enabled, generation };
        match self.entries.binary_search_by(|item| item.component_id.as_str().cmp(component_id)) {
            Ok(index) => self.entries[index] = entry,
            Err(index) if self.entries.len() < MAX_COMPONENTS => self.entries.insert(index, entry),
            Err(_) => return Err("component.activation_capacity_reached"),
        }
        self.revision = generation;
        Ok(true)
    }

    fn validate(&self, person_id: &str) -> Result<(), &'static str> {
        if self.schema_version != ACTIVATION_SCHEMA_VERSION || self.person_id != person_id
            || self.revision == 0 || self.revision > MAX_REVISION
            || self.entries.is_empty() || self.entries.len() > MAX_COMPONENTS
            || self.entries.iter().any(|item| {
                !valid_component_id(&item.component_id) || item.generation == 0 || item.generation > self.revision
            })
            || self.entries.windows(2).any(|items| items[0].component_id >= items[1].component_id)
            || !self.entries.iter().any(|item| item.generation == self.revision)
        {
            return Err(INVALID);
        }
        Ok(())
    }
}

fn valid_component_id(value: &str) -> bool {
    value.len() <= 128 && value.contains('.') && value.split('.').all(|segment| {
        !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    })
}

fn read_snapshot(
    storage: &ComponentInstanceMetadataStore, person_id: &str,
) -> Result<ComponentActivationSnapshot, &'static str> {
    let Some(directory) = storage.activation_directory(person_id, false)? else {
        return Ok(ComponentActivationSnapshot::empty(person_id));
    };
    let path = directory.join(ACTIVATION_FILE_NAME);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(ComponentActivationSnapshot::empty(person_id));
        }
        Err(_) => return Err(UNAVAILABLE),
    };
    if !metadata.is_file() || crate::component_instance_persistence::activation_unsafe_entry(&metadata)
        || metadata.len() > MAX_SETTINGS_BYTES
    {
        return Err(INVALID);
    }
    let mut bytes = Vec::new();
    fs::File::open(path).map_err(|_| UNAVAILABLE)?.take(MAX_SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes).map_err(|_| UNAVAILABLE)?;
    if bytes.len() as u64 > MAX_SETTINGS_BYTES {
        return Err(INVALID);
    }
    let snapshot: ComponentActivationSnapshot = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    snapshot.validate(person_id)?;
    Ok(snapshot)
}

fn publish_snapshot<G>(
    storage: &ComponentInstanceMetadataStore,
    snapshot: &ComponentActivationSnapshot,
    enter_commit: impl FnOnce() -> Result<G, &'static str>,
) -> Result<(), &'static str> {
    let directory = storage.activation_directory(&snapshot.person_id, true)?.ok_or(UNAVAILABLE)?;
    let target = directory.join(ACTIVATION_FILE_NAME);
    let bytes = serde_json::to_vec(snapshot).map_err(|_| INVALID)?;
    if bytes.len() as u64 > MAX_SETTINGS_BYTES {
        return Err(INVALID);
    }
    let temporary = directory.join(format!(".{ACTIVATION_FILE_NAME}.{}.tmp", random_hex(16)?));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&temporary).map_err(|_| UNAVAILABLE)?;
    let written = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = (|| {
        written.map_err(|_| UNAVAILABLE)?;
        let _commit = enter_commit()?;
        replace_activation_snapshot(&temporary, &target).map_err(|_| "component.activation_write_outcome_unknown")
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn replace_activation_snapshot(source: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    { yichen_webview_native::durable_move(source, target, true) }
    #[cfg(not(windows))]
    { fs::rename(source, target) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn component_activation_atomic_conflict_and_invalid_preferences_fail_closed() {
        let root = std::env::temp_dir().join(format!("yichen-component-activation-{}", random_hex(12).unwrap()));
        fs::create_dir(&root).unwrap();
        let result = std::panic::catch_unwind(|| {
            let person = "a".repeat(64);
            let component = "yichen.sample";
            let store = ComponentInstanceMetadataStore::new(root.clone()).unwrap();
            let activation = ComponentActivation::persistent(store.clone());
            assert_eq!(activation.require_enabled(&person, component), Ok(0));
            assert_eq!(activation.set(&person, component, 0, false, || Ok(())), Ok(()));
            let directory = store.activation_directory(&person, false).unwrap().unwrap();
            let path = directory.join(ACTIVATION_FILE_NAME);
            let previous = fs::read(&path).unwrap();
            assert_eq!(activation.set(&person, component, 0, true, || Ok(())), Err("component.activation_revision_conflict"));
            assert_eq!(activation.set(&person, component, 1, true, || Err::<(), _>("identity.commit_admission_busy")), Err("identity.commit_admission_busy"));
            assert_eq!(fs::read(&path).unwrap(), previous);
            assert_eq!(ComponentActivation::persistent(store.clone()).require_enabled(&person, component), Err("component.disabled_by_user"));
            assert_eq!(activation.set(&person, component, 1, true, || Ok(())), Ok(()));
            assert_eq!(ComponentActivation::persistent(store.clone()).require_enabled(&person, component), Ok(2));
            let other = "b".repeat(64);
            let wrong_document = store.activation_directory(&other, true).unwrap().unwrap().join(ACTIVATION_FILE_NAME);
            fs::write(&wrong_document, &previous).unwrap();
            assert_eq!(activation.require_enabled(&other, component), Err(INVALID));
            fs::write(&path, br#"{"schema_version":2}"#).unwrap();
            assert_eq!(activation.require_enabled(&person, component), Err(INVALID));
            assert_eq!(activation.set(&person, component, 2, true, || Ok(())), Err(INVALID));
            assert!(store.load(&person).unwrap().records.is_empty());
        });
        fs::remove_dir_all(root).unwrap();
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}
