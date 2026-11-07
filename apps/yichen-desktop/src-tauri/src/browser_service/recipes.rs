use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    BrowserServiceRecipeParameterValue, BrowserServiceRecipeRef, BrowserServiceViewport,
};

use super::settings::{canonical_http_origin, canonical_policy_origin};

const REGISTRY_SCHEMA_VERSION: u16 = 1;
const MANAGED_RECIPE_FILE: &str = "managed-recipes.v1.json";
const EMPTY_RECIPE_REGISTRY: &[u8] = br#"{"schema_version":1,"recipes":[]}"#;
const MAX_REGISTRY_BYTES: usize = 256 * 1024;
const MAX_RECIPES: usize = 128;
const MAX_PARAMETERS: usize = 32;
const MAX_STEPS: usize = 64;
const MAX_TEXT_BYTES: usize = 4_096;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
#[allow(
    dead_code,
    reason = "Retained unique suffix for the recipe replacement writer and isolated test fixtures; the management writer is not wired in production."
)]
static NEXT_TEMPORARY_FILE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ManagedRecipeParameterKind {
    Text { max_bytes: u32 },
    Integer { minimum: i64, maximum: i64 },
    Boolean,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ManagedRecipeParameter {
    #[serde(default)]
    required: bool,
    #[serde(flatten)]
    kind: ManagedRecipeParameterKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ManagedRecipeAction {
    ClickLastFound,
    TypeParameter { parameter: String },
    SelectParameter { parameter: String },
    PressEnter,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ManagedRecipeStep {
    WaitReady { timeout_ms: u32 },
    WaitDocumentChanged { timeout_ms: u32 },
    Observe { max_text_bytes: u32 },
    FindText { text: String },
    Act { action: ManagedRecipeAction },
    Scroll { delta_y_px: i32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ManagedRecipeTermination {
    SinglePass,
    NoMatch { find_step_index: u16 },
    NoNewRecords,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManagedRecipeLimits {
    pub(crate) viewport: BrowserServiceViewport,
    pub(crate) zoom_percent: u16,
    pub(crate) max_pages: u32,
    pub(crate) max_records: u32,
    pub(crate) max_actions: u32,
    pub(crate) max_duration_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManagedRecipeDescriptor {
    recipe_id: String,
    version: u32,
    origins: Vec<String>,
    #[serde(default)]
    parameters: BTreeMap<String, ManagedRecipeParameter>,
    steps: Vec<ManagedRecipeStep>,
    limits: ManagedRecipeLimits,
    termination: ManagedRecipeTermination,
}

impl ManagedRecipeDescriptor {
    pub(crate) fn recipe_ref(&self) -> BrowserServiceRecipeRef {
        BrowserServiceRecipeRef::new(self.reference_key())
            .expect("validated managed recipe reference")
    }

    pub(crate) fn allows_url(&self, page_url: &str) -> bool {
        canonical_http_origin(page_url)
            .ok()
            .is_some_and(|origin| self.origins.iter().any(|allowed| allowed == &origin))
    }

    pub(crate) fn steps(&self) -> &[ManagedRecipeStep] {
        &self.steps
    }

    pub(crate) fn limits(&self) -> &ManagedRecipeLimits {
        &self.limits
    }

    pub(crate) fn termination(&self) -> &ManagedRecipeTermination {
        &self.termination
    }

    pub(crate) fn validate_parameters(
        &self,
        values: &BTreeMap<String, BrowserServiceRecipeParameterValue>,
    ) -> Result<(), &'static str> {
        if values.len() > MAX_PARAMETERS
            || values
                .keys()
                .any(|name| !self.parameters.contains_key(name))
            || self
                .parameters
                .iter()
                .any(|(name, parameter)| parameter.required && !values.contains_key(name))
        {
            return Err("browser_service.recipe_parameters_invalid");
        }
        for (name, value) in values {
            let parameter = self
                .parameters
                .get(name)
                .ok_or("browser_service.recipe_parameters_invalid")?;
            let valid = match (&parameter.kind, value) {
                (
                    ManagedRecipeParameterKind::Text { max_bytes },
                    BrowserServiceRecipeParameterValue::Text(value),
                ) => value.len() <= *max_bytes as usize && bounded_text(value, true),
                (
                    ManagedRecipeParameterKind::Integer { minimum, maximum },
                    BrowserServiceRecipeParameterValue::Integer(value),
                ) => (*minimum..=*maximum).contains(value),
                (
                    ManagedRecipeParameterKind::Boolean,
                    BrowserServiceRecipeParameterValue::Boolean(_),
                ) => true,
                _ => false,
            };
            if !valid {
                return Err("browser_service.recipe_parameters_invalid");
            }
        }
        Ok(())
    }

    fn reference_key(&self) -> String {
        format!("{}@{}", self.recipe_id, self.version)
    }

    fn validate(&self) -> Result<(), &'static str> {
        validate_token(&self.recipe_id)?;
        // v1 surface request grants are exact-origin. Rejecting multi-origin
        // recipes here keeps the management declaration truthful until a
        // separately reviewed resource-origin allowlist exists.
        if self.version == 0 || self.origins.len() != 1 {
            return Err("browser_service.recipe_invalid");
        }
        BrowserServiceRecipeRef::new(self.reference_key())
            .map_err(|_| "browser_service.recipe_invalid")?;
        let mut origins = BTreeSet::new();
        for origin in &self.origins {
            if !canonical_policy_origin(origin).is_ok_and(|value| value.as_str() == origin.as_str())
                || !origins.insert(origin)
            {
                return Err("browser_service.recipe_origin_invalid");
            }
        }
        if self.parameters.len() > MAX_PARAMETERS {
            return Err("browser_service.recipe_parameters_invalid");
        }
        for (name, parameter) in &self.parameters {
            validate_token(name)?;
            match &parameter.kind {
                ManagedRecipeParameterKind::Text { max_bytes }
                    if *max_bytes > 0 && *max_bytes as usize <= MAX_TEXT_BYTES => {}
                ManagedRecipeParameterKind::Integer { minimum, maximum }
                    if minimum <= maximum
                        && *minimum >= -MAX_SAFE_INTEGER
                        && *maximum <= MAX_SAFE_INTEGER => {}
                ManagedRecipeParameterKind::Boolean => {}
                _ => return Err("browser_service.recipe_parameters_invalid"),
            }
        }
        self.validate_limits()?;
        self.validate_steps()
    }

    fn validate_limits(&self) -> Result<(), &'static str> {
        self.limits
            .viewport
            .validate()
            .map_err(|_| "browser_service.recipe_limits_invalid")?;
        if !(25..=500).contains(&self.limits.zoom_percent)
            || !(1..=100).contains(&self.limits.max_pages)
            || !(1..=50_000).contains(&self.limits.max_records)
            || !(1..=1_000).contains(&self.limits.max_actions)
            || !(1_000..=1_800_000).contains(&self.limits.max_duration_ms)
        {
            return Err("browser_service.recipe_limits_invalid");
        }
        Ok(())
    }

    fn validate_steps(&self) -> Result<(), &'static str> {
        if self.steps.is_empty() || self.steps.len() > MAX_STEPS {
            return Err("browser_service.recipe_steps_invalid");
        }
        for step in &self.steps {
            match step {
                ManagedRecipeStep::WaitReady { timeout_ms }
                | ManagedRecipeStep::WaitDocumentChanged { timeout_ms }
                    if *timeout_ms == 0 || *timeout_ms > self.limits.max_duration_ms =>
                {
                    return Err("browser_service.recipe_steps_invalid");
                }
                ManagedRecipeStep::Observe { max_text_bytes }
                    if *max_text_bytes == 0 || *max_text_bytes as usize > MAX_TEXT_BYTES =>
                {
                    return Err("browser_service.recipe_steps_invalid");
                }
                ManagedRecipeStep::FindText { text } if !bounded_text(text, false) => {
                    return Err("browser_service.recipe_steps_invalid");
                }
                ManagedRecipeStep::Act {
                    action:
                        ManagedRecipeAction::TypeParameter { parameter }
                        | ManagedRecipeAction::SelectParameter { parameter },
                } if !matches!(
                    self.parameters.get(parameter).map(|value| &value.kind),
                    Some(ManagedRecipeParameterKind::Text { .. })
                ) =>
                {
                    return Err("browser_service.recipe_steps_invalid");
                }
                ManagedRecipeStep::Scroll { delta_y_px }
                    if *delta_y_px == 0 || delta_y_px.unsigned_abs() > 100_000 =>
                {
                    return Err("browser_service.recipe_steps_invalid");
                }
                _ => {}
            }
        }
        let actions_per_page = self
            .steps
            .iter()
            .filter(|step| {
                matches!(
                    step,
                    ManagedRecipeStep::Act { .. } | ManagedRecipeStep::Scroll { .. }
                )
            })
            .count() as u32;
        let waits_per_page_ms = self.steps.iter().fold(0_u32, |total, step| {
            total.saturating_add(match step {
                ManagedRecipeStep::WaitReady { timeout_ms }
                | ManagedRecipeStep::WaitDocumentChanged { timeout_ms } => *timeout_ms,
                _ => 0,
            })
        });
        if actions_per_page.saturating_mul(self.limits.max_pages) > self.limits.max_actions
            || waits_per_page_ms.saturating_mul(self.limits.max_pages) > self.limits.max_duration_ms
        {
            return Err("browser_service.recipe_limits_invalid");
        }
        match &self.termination {
            ManagedRecipeTermination::SinglePass if self.limits.max_pages != 1 => {
                Err("browser_service.recipe_termination_invalid")
            }
            ManagedRecipeTermination::NoMatch { find_step_index } => {
                match self.steps.get(*find_step_index as usize) {
                    Some(ManagedRecipeStep::FindText { .. }) => Ok(()),
                    _ => Err("browser_service.recipe_termination_invalid"),
                }
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedRecipeRegistryDocument {
    schema_version: u16,
    recipes: Vec<ManagedRecipeDescriptor>,
}

/// Immutable parsed view. Management replaces the complete document atomically.
#[derive(Clone)]
pub(crate) struct ManagedRecipeRegistry {
    recipes: BTreeMap<String, ManagedRecipeDescriptor>,
}

impl ManagedRecipeRegistry {
    pub(crate) fn load_json(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.is_empty() || bytes.len() > MAX_REGISTRY_BYTES {
            return Err("browser_service.recipe_registry_invalid");
        }
        let document = serde_json::from_slice::<ManagedRecipeRegistryDocument>(bytes)
            .map_err(|_| "browser_service.recipe_registry_invalid")?;
        if document.schema_version != REGISTRY_SCHEMA_VERSION
            || document.recipes.len() > MAX_RECIPES
        {
            return Err("browser_service.recipe_registry_invalid");
        }
        let mut recipes = BTreeMap::new();
        for recipe in document.recipes {
            recipe.validate()?;
            if recipes.insert(recipe.reference_key(), recipe).is_some() {
                return Err("browser_service.recipe_registry_invalid");
            }
        }
        Ok(Self { recipes })
    }

    pub(crate) fn lookup(
        &self,
        recipe_ref: &BrowserServiceRecipeRef,
    ) -> Option<&ManagedRecipeDescriptor> {
        self.recipes.get(recipe_ref.as_str())
    }

    #[allow(
        dead_code,
        reason = "Retained count projection for the tested recipe-management snapshot; production management is not wired."
    )]
    pub(crate) fn len(&self) -> usize {
        self.recipes.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "Retained trusted recipe-management snapshot DTO; its production management port is not wired."
)]
pub(crate) struct ManagedRecipeSnapshot {
    pub(crate) content_digest: String,
    pub(crate) recipe_count: usize,
}

struct ManagedRecipeState {
    registry: ManagedRecipeRegistry,
    #[allow(
        dead_code,
        reason = "Retained revision digest for the tested recipe compare-and-swap management port."
    )]
    content_digest: String,
}

/// The single person-scoped management/runtime view of managed recipes.
pub(crate) struct ManagedRecipeStore {
    #[allow(
        dead_code,
        reason = "Retained persistence path for the recipe replacement management port."
    )]
    path: PathBuf,
    state: Mutex<ManagedRecipeState>,
}

impl ManagedRecipeStore {
    pub(crate) fn open(service_root: &Path) -> Result<Self, &'static str> {
        let root = canonical_plain_directory(service_root)?;
        let path = root.join(MANAGED_RECIPE_FILE);
        let bytes = read_registry(&path)?;
        let registry = ManagedRecipeRegistry::load_json(&bytes)?;
        Ok(Self {
            path,
            state: Mutex::new(ManagedRecipeState {
                registry,
                content_digest: content_digest(&bytes),
            }),
        })
    }

    #[allow(
        dead_code,
        reason = "Retained read side of the tested trusted recipe-management port; production management is not wired."
    )]
    pub(crate) fn snapshot(&self) -> Result<ManagedRecipeSnapshot, &'static str> {
        let state = self
            .state
            .lock()
            .map_err(|_| "browser_service.recipe_registry_unavailable")?;
        Ok(ManagedRecipeSnapshot {
            content_digest: state.content_digest.clone(),
            recipe_count: state.registry.len(),
        })
    }

    pub(crate) fn lookup(
        &self,
        recipe_ref: &BrowserServiceRecipeRef,
    ) -> Result<Option<ManagedRecipeDescriptor>, &'static str> {
        self.state
            .lock()
            .map_err(|_| "browser_service.recipe_registry_unavailable")
            .map(|state| state.registry.lookup(recipe_ref).cloned())
    }

    #[allow(
        dead_code,
        reason = "Retained compare-and-swap recipe-management writer exercised by tests; production management is not wired."
    )]
    pub(crate) fn replace(
        &self,
        expected_content_digest: &str,
        bytes: &[u8],
    ) -> Result<ManagedRecipeSnapshot, &'static str> {
        let registry = ManagedRecipeRegistry::load_json(bytes)?;
        let digest = content_digest(bytes);
        let mut state = self
            .state
            .lock()
            .map_err(|_| "browser_service.recipe_registry_unavailable")?;
        if state.content_digest != expected_content_digest {
            return Err("browser_service.recipe_registry_conflict");
        }
        write_registry(&self.path, bytes)?;
        *state = ManagedRecipeState {
            registry,
            content_digest: digest.clone(),
        };
        Ok(ManagedRecipeSnapshot {
            content_digest: digest,
            recipe_count: state.registry.len(),
        })
    }
}

fn canonical_plain_directory(path: &Path) -> Result<PathBuf, &'static str> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| "browser_service.recipe_registry_unavailable")?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("browser_service.recipe_registry_path_unsafe");
    }
    fs::canonicalize(path).map_err(|_| "browser_service.recipe_registry_unavailable")
}

fn read_registry(path: &Path) -> Result<Vec<u8>, &'static str> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(EMPTY_RECIPE_REGISTRY.to_vec());
        }
        Err(_) => return Err("browser_service.recipe_registry_unavailable"),
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() == 0
        || metadata.len() > MAX_REGISTRY_BYTES as u64
    {
        return Err("browser_service.recipe_registry_path_unsafe");
    }
    fs::read(path).map_err(|_| "browser_service.recipe_registry_unavailable")
}

#[allow(
    dead_code,
    reason = "Retained atomic recipe persistence adapter for the tested replacement port; production management is not wired."
)]
fn write_registry(path: &Path, bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.is_empty() || bytes.len() > MAX_REGISTRY_BYTES {
        return Err("browser_service.recipe_registry_invalid");
    }
    if fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.file_type().is_symlink() || !metadata.is_file())
    {
        return Err("browser_service.recipe_registry_path_unsafe");
    }
    let temporary = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        NEXT_TEMPORARY_FILE.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| "browser_service.recipe_registry_unavailable")?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| "browser_service.recipe_registry_unavailable")?;
        drop(file);
        yichen_webview_native::durable_move(&temporary, path, true)
            .map_err(|_| "browser_service.recipe_registry_unavailable")
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn content_digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn validate_token(value: &str) -> Result<(), &'static str> {
    if value.is_empty()
        || value.len() > 96
        || !value.is_ascii()
        || !value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
    {
        return Err("browser_service.recipe_invalid");
    }
    Ok(())
}

fn bounded_text(value: &str, allow_empty: bool) -> bool {
    (allow_empty || !value.is_empty())
        && value.len() <= MAX_TEXT_BYTES
        && !value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_root(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "yichen-browser-recipes-{name}-{}-{}",
            std::process::id(),
            NEXT_TEMPORARY_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).expect("fixture root");
        path
    }

    fn registry_json() -> Vec<u8> {
        br#"{
          "schema_version": 1,
          "recipes": [{
            "recipe_id": "managed-pagination",
            "version": 1,
            "origins": ["https://browser-fixture.invalid"],
            "parameters": {"query": {"required": false, "kind": "text", "max_bytes": 64}},
            "steps": [
              {"kind": "wait_ready", "timeout_ms": 2500},
              {"kind": "observe", "max_text_bytes": 4096},
              {"kind": "find_text", "text": "Next"},
              {"kind": "act", "action": {"kind": "click_last_found"}},
              {"kind": "wait_document_changed", "timeout_ms": 2500}
            ],
            "limits": {
              "viewport": {"width_px": 1280, "height_px": 720},
              "zoom_percent": 100,
              "max_pages": 10,
              "max_records": 500,
              "max_actions": 20,
              "max_duration_ms": 60000
            },
            "termination": {"kind": "no_match", "find_step_index": 2}
          }]
        }"#
        .to_vec()
    }

    #[test]
    fn management_load_freezes_lookup_origin_and_parameters() {
        let mut source = registry_json();
        let registry = ManagedRecipeRegistry::load_json(&source).expect("registry");
        source.clear();
        assert_eq!(registry.len(), 1);
        let reference = BrowserServiceRecipeRef::new("managed-pagination@1").expect("ref");
        let recipe = registry.lookup(&reference).expect("recipe");
        assert_eq!(recipe.recipe_ref(), reference);
        assert!(recipe.allows_url("https://browser-fixture.invalid/page/2"));
        assert!(!recipe.allows_url("https://other.invalid/page/2"));
        let mut parameters = BTreeMap::new();
        parameters.insert(
            "query".to_owned(),
            BrowserServiceRecipeParameterValue::Text("bounded".to_owned()),
        );
        assert!(recipe.validate_parameters(&parameters).is_ok());
        parameters.insert(
            "selector".to_owned(),
            BrowserServiceRecipeParameterValue::Text("#private".to_owned()),
        );
        assert!(recipe.validate_parameters(&parameters).is_err());
    }

    #[test]
    fn invalid_origin_limits_and_unknown_fields_fail_closed() {
        let original = String::from_utf8(registry_json()).expect("utf8");
        let bad_origin = original.replace(
            "https://browser-fixture.invalid",
            "https://browser-fixture.invalid/private",
        );
        assert!(ManagedRecipeRegistry::load_json(bad_origin.as_bytes()).is_err());
        let multiple_origins = original.replace(
            "\"origins\": [\"https://browser-fixture.invalid\"]",
            "\"origins\": [\"https://browser-fixture.invalid\", \"https://cdn.browser-fixture.invalid\"]",
        );
        assert!(ManagedRecipeRegistry::load_json(multiple_origins.as_bytes()).is_err());
        let bad_limit = original.replace("\"max_pages\": 10", "\"max_pages\": 1001");
        assert!(ManagedRecipeRegistry::load_json(bad_limit.as_bytes()).is_err());
        let zero_scroll = original.replace(
            "{\"kind\": \"observe\", \"max_text_bytes\": 4096}",
            "{\"kind\": \"observe\", \"max_text_bytes\": 4096}, {\"kind\": \"scroll\", \"delta_y_px\": 0}",
        );
        assert!(ManagedRecipeRegistry::load_json(zero_scroll.as_bytes()).is_err());
        let unknown = original.replace(
            "\"timeout_ms\": 2500",
            "\"timeout_ms\": 2500, \"selector\": \"body\"",
        );
        assert!(ManagedRecipeRegistry::load_json(unknown.as_bytes()).is_err());
        let unknown_parameter = original.replace(
            "\"max_bytes\": 64",
            "\"max_bytes\": 64, \"selector\": \"body\"",
        );
        assert!(ManagedRecipeRegistry::load_json(unknown_parameter.as_bytes()).is_err());

        let nested_capture = original.replace(
            "{\"kind\": \"wait_document_changed\", \"timeout_ms\": 2500}",
            "{\"kind\": \"wait_document_changed\", \"timeout_ms\": 2500}, {\"kind\": \"capture\"}",
        );
        assert!(
            ManagedRecipeRegistry::load_json(nested_capture.as_bytes()).is_err(),
            "recipe screenshots must use the separately governed browser_capture tool"
        );
    }

    #[test]
    fn parameter_types_and_termination_are_validated() {
        let registry = ManagedRecipeRegistry::load_json(&registry_json()).expect("registry");
        let reference = BrowserServiceRecipeRef::new("managed-pagination@1").expect("ref");
        let recipe = registry.lookup(&reference).expect("recipe");
        let wrong = BTreeMap::from([(
            "query".to_owned(),
            BrowserServiceRecipeParameterValue::Boolean(true),
        )]);
        assert!(recipe.validate_parameters(&wrong).is_err());

        let invalid_termination = String::from_utf8(registry_json())
            .expect("utf8")
            .replace("\"find_step_index\": 2", "\"find_step_index\": 1");
        assert!(ManagedRecipeRegistry::load_json(invalid_termination.as_bytes()).is_err());
    }

    #[test]
    fn managed_store_atomically_replaces_with_digest_cas() {
        let root = fixture_root("store-cas");
        let store = ManagedRecipeStore::open(&root).expect("store");
        let empty = store.snapshot().expect("empty snapshot");
        assert_eq!(empty.recipe_count, 0);

        let installed = store
            .replace(&empty.content_digest, &registry_json())
            .expect("install");
        assert_eq!(installed.recipe_count, 1);
        assert_ne!(installed.content_digest, empty.content_digest);
        let reference = BrowserServiceRecipeRef::new("managed-pagination@1").expect("ref");
        assert!(store.lookup(&reference).expect("lookup").is_some());
        assert_eq!(
            store.replace(&empty.content_digest, EMPTY_RECIPE_REGISTRY),
            Err("browser_service.recipe_registry_conflict")
        );

        let persisted = fs::read(root.join(MANAGED_RECIPE_FILE)).expect("persisted registry");
        assert_eq!(content_digest(&persisted), installed.content_digest);
        drop(store);
        assert_eq!(
            ManagedRecipeStore::open(&root)
                .expect("reopen")
                .snapshot()
                .expect("snapshot"),
            installed
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn malicious_management_document_is_rejected_without_replacing_registry() {
        let root = fixture_root("store-reject");
        let store = ManagedRecipeStore::open(&root).expect("store");
        let initial = store.snapshot().expect("snapshot");
        let malicious = br#"{
          "schema_version": 1,
          "recipes": [],
          "javascript": "fetch('file:///private')",
          "command": "powershell"
        }"#;
        assert_eq!(
            store.replace(&initial.content_digest, malicious),
            Err("browser_service.recipe_registry_invalid")
        );
        assert_eq!(store.snapshot().expect("unchanged"), initial);
        assert!(!root.join(MANAGED_RECIPE_FILE).exists());
        fs::remove_dir_all(root).expect("cleanup");
    }
}
