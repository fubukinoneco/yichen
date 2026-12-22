use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path};

use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{MaintenanceResult, builtin_models, tree};
use crate::activation::{LEGACY_DEPENDENCY_SCRIPTS, REQUIRED_ROOT_SCRIPTS, SHORT_STARTUP_PROTOCOL};

pub const RELEASE_MANIFEST: &str = "yichen-release-manifest.json";
pub const HELPER_PATH: &str = "runtime/maintenance/yichen-updater.exe";
pub(crate) const MAX_MANIFEST_BYTES: u64 = 32 * 1024 * 1024;
pub(crate) const A07_BUILD_ID: &str = "c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730";
pub(crate) const A07_MANIFEST_SHA256: &str = "12fba956c40534cbd0499a8e787952cb6f9b3e7cff74d9062e721b656fe86737";
const A07_SOURCE_CATALOG_SHA256: &str = "795e4799dd022a41c11249cda375c96d88ccea580dfac4c7c243958275a333d3";
const TAURI_PERSISTENCE_PATH: &str = "apps/yichen-desktop/src-tauri/tauri.conf.json";
const TAURI_PERSISTENCE_SELECTOR: &str = "json:tauri-config-without-release-version";
const A07_WEBVIEW_SOURCE_SHA256: &str = "361f444938bda3cc356c48cd14fc1095b7734e8da88509a371e0c69c4d02d4e7";
const A07_WEBVIEW_PROJECTION_SHA256: &str = "d94da70cc101c0ace5fae10f0ea388da43573b5190e35ba8f9ab7744e06c35ab";
// Reviewed in-memory approval assembly and directory-policy changes, not a general source-hash exemption.
const A07_APPROVAL_SOURCE_TRANSITIONS: &[(&str, &str, &str, &str, &str)] = &[
    ("s0247", "core/beichen_hub/application.py", "python:items:method.BeichenApplication.__init__",
        "6802610f96ed72e18de683d4dd42939c2be1af5b8614c6f31c4da13529280bc7",
        "b8c0e1ed153365eb4102b16f4c0ab3808cda623767daa6da5659c6727167db52"),
    ("s0252", "core/beichen_hub/capabilities/engineering/scope.py", "python:items:class.EngineeringScopeResolver,class.ResolvedEngineeringPath",
        "1551533e23119d8eb2331f3205a38d949e26ae19a4f45bc4a95fe0bd94fbb7d5",
        "36a804a0794e5b3d15b0c10be2c0f34a8ba964f5787bcb736a13a5d7e04dc300"),
    ("s0253", "core/beichen_hub/capabilities/engineering/provider.py", "python:items:method.EngineeringCapabilityProvider.__init__",
        "d4590009810a751cff21e57326f85be1ac653c10172f51c0464b91e9ace12239",
        "00579ea46758e0a715095140092df34da25c998ab02a02d1c81e5c7c94dc2276"),
];
const A07_MEME_SOURCE_SHA256: &str = "af4b2e121e876f191d7869acc97ef411c86712e2f64fbaaaf5448c7fc11c89b1";
const A07_MEME_SELECTOR: &str = "python:items:definition._SCHEMA,method.MemeLibraryService.__init__,method.MemeLibraryService._attachment,method.MemeLibraryService._finish_snapshot,method.MemeLibraryService._initialize,method.MemeLibraryService._item,method.MemeLibraryService._persist_snapshot_request,method.MemeLibraryService.freeze_profile,method.MemeLibraryService.outgoing_path,method.MemeLibraryService.owns_snapshot_retention,method.MemeLibraryService.prepare_attachment,method.MemeLibraryService.read_outgoing,method.MemeLibraryService.select";
pub(crate) const DEFERRED_EMPTY_MEME_SCOPE: &str = "a07_empty_meme_catalog_schema_0_to_1";
pub(crate) mod a08_reviewed_20261104;
pub(crate) mod fast_program;
pub(crate) mod local_020_to_021;
mod local_021_to_022;
mod local_023_to_024;
mod local_026;
#[cfg(all(test, windows))]
pub(crate) use local_026::rolling_fixture::with_rolling_setup_review;
mod managed_reviewed;
pub(crate) mod p17_bootstrap;
pub(crate) mod short_reviewed;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProgramOnlyTransition {
    SameContract,
    SameBrowserModuleV2Contract,
    DeferredEmptyMemeInitialization,
    ReviewedA08CatalogDeclaration,
    ReviewedManagedStateDeclaration,
    ReviewedA09ShortSlots,
    ReviewedBrowserModuleV2,
    ReviewedBrowserModuleV2OwnerForward,
    ReviewedLocal020To021,
    ReviewedLocal021To022,
    ReviewedLocal023To024,
    ReviewedLocal026,
    ReviewedP17DeferredServerMigration,
}

impl ProgramOnlyTransition {
    pub(crate) fn uses_browser_module_v2_scope(self) -> bool {
        self.is_browser_module_v2_first_switch() || matches!(self, Self::SameBrowserModuleV2Contract
            | Self::ReviewedLocal020To021 | Self::ReviewedLocal021To022 | Self::ReviewedLocal023To024 | Self::ReviewedLocal026)
    }

    pub(crate) fn is_browser_module_v2_first_switch(self) -> bool {
        matches!(self, Self::ReviewedBrowserModuleV2 | Self::ReviewedBrowserModuleV2OwnerForward)
    }
}

// Read-only release gate. This does not grant a transaction classification,
// and never participates in online forward admission.
pub(crate) fn check_local_setup_metadata(target: &PortableRelease, current: &PortableRelease) -> MaintenanceResult<()> {
    local_026::classify_bound_pair(target, current).map(|_| ())
}

// Only callers that have established the archive binding or authenticated its
// retained data-only recovery point may use the local Setup review edges.
pub(crate) fn classify_verified_setup_transition(target: &PortableRelease, current: &PortableRelease) -> MaintenanceResult<ProgramOnlyTransition> {
    if local_026::targets(target) {
        local_026::classify_bound_pair(target, current)
    } else if local_023_to_024::targets(target) {
        local_023_to_024::classify_bound_pair(target, current)
    } else if local_021_to_022::reserves(current, target) {
        local_021_to_022::classify_bound_pair(target, current)
    } else {
        local_020_to_021::classify_bound_pair(target, current)
    }
}

fn is_a07_meme_source(source: &PersistentSourceBinding) -> bool {
    source.source_id == "s0071" && source.path == "core/beichen_hub/memes/service.py"
        && source.selector == A07_MEME_SELECTOR && source.sha256 == A07_MEME_SOURCE_SHA256 && source.value.is_none()
}

fn is_a07_webview_source(source: &PersistentSourceBinding) -> bool {
    source.source_id == "s0005" && source.path == TAURI_PERSISTENCE_PATH
        && source.selector == "json:document" && source.sha256 == A07_WEBVIEW_SOURCE_SHA256 && source.value.is_none()
}

fn is_a07_webview_projection(source: &PersistentSourceBinding) -> bool {
    source.source_id == "s0005" && source.path == TAURI_PERSISTENCE_PATH
        && source.selector == TAURI_PERSISTENCE_SELECTOR && source.sha256 == A07_WEBVIEW_PROJECTION_SHA256 && source.value.is_none()
}

fn is_a07_approval_source(source: &PersistentSourceBinding) -> bool {
    A07_APPROVAL_SOURCE_TRANSITIONS.iter().any(|(id, path, selector, previous_sha, _)|
        source.source_id == *id && source.path == *path && source.selector == *selector
            && source.sha256 == *previous_sha && source.value.is_none())
}

fn is_a07_approval_source_transition(previous: &PersistentSourceBinding, target: &PersistentSourceBinding) -> bool {
    is_a07_approval_source(previous)
        && A07_APPROVAL_SOURCE_TRANSITIONS.iter().any(|(id, path, selector, _, target_sha)|
            previous.source_id == *id && target.source_id == *id && target.path == *path && target.selector == *selector
                && target.sha256 == *target_sha && target.value.is_none())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseFile {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceSupport {
    pub schema_version: u32,
    pub postgres_major_version: u32,
    pub owner_schema_matrix: serde_json::Value,
    pub design_layout_version: u32,
    pub helper: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidecar_schema_matrix: Option<SidecarSchemaMatrix>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistent_owner_catalog: Option<PersistentOwnerCatalog>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistentOwnerCatalog {
    pub schema_version: u32,
    pub product: String,
    pub coverage_profile: String,
    pub roots: Vec<PersistentRoot>,
    pub source_bindings: Vec<PersistentSourceBinding>,
    pub owners: Vec<PersistentOwner>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistentRoot {
    pub root_id: String,
    pub backup_scope: String,
    pub path_template: String,
    pub construction_sources: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistentSourceBinding {
    pub source_id: String,
    pub path: String,
    pub selector: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistentOwner {
    pub owner: String,
    pub leaves: Vec<PersistentLeaf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistentLeaf {
    pub leaf_id: String,
    #[serde(deserialize_with = "required_catalog_parent")]
    pub parent: Option<String>,
    pub root_binding: PersistentRootBinding,
    pub scope_binding: String,
    pub writer_bindings: Vec<String>,
    pub reader_bindings: Vec<String>,
    pub format_descriptor: PersistentFormatDescriptor,
    pub codec_bindings: Vec<String>,
    pub dependencies: Vec<String>,
    pub preservation: String,
    pub admission_status: String,
    pub probe_binding: PersistentProbeBinding,
}

fn required_catalog_parent<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistentRootBinding {
    pub root_id: String,
    pub paths: Vec<String>,
    pub construction_sources: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistentProbeBinding {
    pub reader_bindings: Vec<String>,
    pub runtime_status: String,
    pub gap: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PersistentFormatDescriptor {
    Integer { read_versions: Vec<u32>, write_versions: Vec<u32>, source_bindings: Vec<String> },
    Literal { read_versions: Vec<String>, write_versions: Vec<String>, source_bindings: Vec<String> },
    Tuple { fields: Vec<PersistentFormatField> },
    UnversionedCodec,
    OpaqueBytes,
    ExternalFormat { name: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistentFormatField {
    pub name: String,
    pub descriptor: PersistentFormatDescriptor,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CatalogBounds {
    Exact,
    ExtendBundled,
    PriorToBundled,
}

fn sorted_unique<T: Ord>(values: &[T], nonempty: bool) -> bool {
    (!nonempty || !values.is_empty()) && values.windows(2).all(|pair| pair[0] < pair[1])
}

fn catalog_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.as_bytes()[0].is_ascii_lowercase()
        && value.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.-".contains(&byte))
}

fn catalog_path(value: &str) -> bool {
    const FIELDS: &[&str] = &["person", "workspace", "member_hex", "instance_digest", "component", "file", "hash",
        "binding", "owner", "session", "provider", "id", "storage_key", "filename", "account",
        "credential_id", "credential_revision", "owner_sha256", "binding_sha256", "namespace", "prefix"];
    const OCCURRENCE_PATH: &str =
        "conversation_framework/schedule_occurrences/v1/{owner_sha256}/{prefix}/{id}.json";
    const DOCUMENT_NAMESPACE_PATHS: &[&str] = &[
        "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-0.json",
        "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-1.json",
        "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/chunks/{hash}.bin",
    ];
    if value.is_empty() || value.len() > 512 || value.starts_with('/')
        || value.contains(['\\', ':', '\0', '*', '?', '<', '>', '|'])
        || value.split('/').any(|part| matches!(part, "" | "." | "..")) { return false; }
    if value.contains("{namespace}") && !DOCUMENT_NAMESPACE_PATHS.contains(&value) { return false; }
    if value.contains("{prefix}") && value != OCCURRENCE_PATH { return false; }
    let mut remainder = value;
    while let Some(start) = remainder.find('{') {
        if remainder[..start].contains('}') { return false; }
        let Some(end) = remainder[start + 1..].find('}') else { return false; };
        if !FIELDS.contains(&&remainder[start + 1..start + 1 + end]) { return false; }
        remainder = &remainder[start + end + 2..];
    }
    !remainder.contains('}')
}

fn catalog_source_selector(value: &str) -> bool {
    let parts: Vec<_> = value.split(':').collect();
    let identifier = |name: &str| !name.is_empty()
        && (name.as_bytes()[0].is_ascii_alphabetic() || b"_$".contains(&name.as_bytes()[0]))
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_$".contains(&byte));
    match parts.as_slice() {
        ["rust" | "python" | "typescript", "module"] | ["json" | "sql", "document"]
            | ["json", "tauri-config-without-release-version"] => true,
        [language, kind, name] => match (*language, *kind) {
            ("rust", "const" | "definition" | "struct" | "enum" | "fn" | "impl")
                | ("python", "class" | "function" | "assignment" | "definition")
                | ("typescript", "declaration" | "literal") => identifier(name),
            ("python", "literal-field") => name.split('.').count() == 2 && name.split('.').all(identifier),
            ("rust" | "python" | "typescript", "items") => {
                let names: Vec<_> = name.split(',').collect();
                sorted_unique(&names, true) && names.iter().all(|item| item.split('.').all(identifier))
            }
            _ => false,
        },
        _ => false,
    }
}

impl PersistentFormatDescriptor {
    fn same_shape(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Integer { source_bindings, .. }, Self::Integer { source_bindings: expected, .. })
                | (Self::Literal { source_bindings, .. }, Self::Literal { source_bindings: expected, .. }) => source_bindings == expected,
            (Self::UnversionedCodec, Self::UnversionedCodec) | (Self::OpaqueBytes, Self::OpaqueBytes)
                | (Self::ExternalFormat { .. }, Self::ExternalFormat { .. }) => true,
            (Self::Tuple { fields }, Self::Tuple { fields: expected }) => fields.len() == expected.len()
                && fields.iter().zip(expected).all(|(field, other)| field.name == other.name && field.descriptor.same_shape(&other.descriptor)),
            _ => false,
        }
    }

    fn validate(&self, sources: &BTreeMap<&str, &PersistentSourceBinding>, used: &mut BTreeSet<String>, depth: u32) -> bool {
        if depth >= 8 { return false; }
        let refs = |values: &[String], used: &mut BTreeSet<String>| {
            if !sorted_unique(values, true) || values.iter().any(|id| !sources.contains_key(id.as_str())) { return false; }
            used.extend(values.iter().cloned()); true
        };
        match self {
            Self::Integer { read_versions, write_versions, source_bindings } => {
                sorted_unique(read_versions, true) && sorted_unique(write_versions, true)
                    && read_versions.iter().all(|value| *value > 0)
                    && write_versions.iter().all(|value| read_versions.contains(value)) && refs(source_bindings, used)
                    && source_bindings.iter().all(|id| sources[id.as_str()].value.as_ref().is_none_or(|value| {
                        let values = value.as_array().cloned().unwrap_or_else(|| vec![value.clone()]);
                        !values.is_empty() && values.iter().all(|item| item.as_u64().is_some_and(|item|
                            item <= u32::MAX as u64 && read_versions.contains(&(item as u32))))
                    }))
            }
            Self::Literal { read_versions, write_versions, source_bindings } => {
                sorted_unique(read_versions, true) && sorted_unique(write_versions, true)
                    && read_versions.iter().all(|value| !value.is_empty() && value.len() <= 128)
                    && write_versions.iter().all(|value| read_versions.contains(value)) && refs(source_bindings, used)
                    && source_bindings.iter().all(|id| sources[id.as_str()].value.as_ref().is_none_or(|value| {
                        let values = value.as_array().cloned().unwrap_or_else(|| vec![value.clone()]);
                        !values.is_empty() && values.iter().all(|item| item.as_str().is_some_and(|item|
                            read_versions.iter().any(|accepted| accepted == item)))
                    }))
            }
            Self::Tuple { fields } => sorted_unique(&fields.iter().map(|field| &field.name).collect::<Vec<_>>(), true)
                && fields.iter().all(|field| catalog_id(&field.name) && field.descriptor.validate(sources, used, depth + 1)),
            Self::UnversionedCodec | Self::OpaqueBytes => true,
            Self::ExternalFormat { name } => !name.is_empty() && name.len() <= 128,
        }
    }
}

impl PersistentOwnerCatalog {
    fn bundled() -> MaintenanceResult<&'static Self> {
        #[cfg(test)]
        if let Some(historical) = p17_bootstrap::historical_browser_catalog_override() {
            return Ok(historical);
        }
        static BUNDLED: std::sync::OnceLock<MaintenanceResult<PersistentOwnerCatalog>> = std::sync::OnceLock::new();
        BUNDLED.get_or_init(|| serde_json::from_str(include_str!("../../../architecture/persistent_owner_catalog.json"))
            .map_err(|_| "maintenance.persistent_catalog_invalid".into())).as_ref().map_err(Clone::clone)
    }

    fn validate(&self) -> MaintenanceResult<()> {
        self.validate_profile(false, false, false)
    }

    fn validate_profile(&self, legacy_a07: bool, reviewed_a08: bool, reviewed_managed: bool) -> MaintenanceResult<()> {
        let invalid = || "maintenance.package_support_declaration_invalid".to_owned();
        if legacy_a07 {
            let exact = serde_json::to_value(self).ok().map(a08_reviewed_20261104::canonical)
                .and_then(|value| serde_json::to_vec(&value).ok())
                .is_some_and(|bytes| format!("{:x}", Sha256::digest(bytes)) == A07_SOURCE_CATALOG_SHA256);
            return if !reviewed_a08 && !reviewed_managed && exact { Ok(()) } else { Err(invalid()) };
        }
        if reviewed_managed {
            return if !reviewed_a08 && managed_reviewed::exact_legacy_catalog(self) { Ok(()) } else { Err(invalid()) };
        }
        if reviewed_a08 {
            return if a08_reviewed_20261104::exact_source_catalog(self) { Ok(()) } else { Err(invalid()) };
        }
        self.validate_bundled_bounds(CatalogBounds::Exact)
    }

    fn validate_bundled_bounds(&self, bounds: CatalogBounds) -> MaintenanceResult<()> {
        const SCOPES: &[&str] = &["data_root", "person", "workspace", "identity_sidecar", "instance", "member_projection",
            "system", "portable", "os_user", "webview_origin", "app_local", "installation"];
        const PRESERVATION: &[&str] = &["authoritative", "pending_responsibility", "portable_import", "opaque_authority",
            "derived_with_authority", "historical_readonly"];
        let invalid = || "maintenance.package_support_declaration_invalid".to_owned();
        let baseline = Self::bundled()?;
        if self.schema_version != 1 || self.product != "yichen" || self.coverage_profile != "persistent-owners-20261026"
            || self.source_bindings.is_empty() || self.source_bindings.len() > 2048 || self.owners.is_empty() || self.owners.len() > 256
            || !sorted_unique(&self.source_bindings.iter().map(|item| &item.source_id).collect::<Vec<_>>(), true)
            || !sorted_unique(&self.owners.iter().map(|item| &item.owner).collect::<Vec<_>>(), true)
            || self.roots != baseline.roots
            || bounds != CatalogBounds::Exact
                && self.owners.iter().map(|o| &o.owner).ne(baseline.owners.iter().map(|o| &o.owner)) {
            return Err(invalid());
        }
        let sources: BTreeMap<_, _> = self.source_bindings.iter().map(|binding| (binding.source_id.as_str(), binding)).collect();
        let expected_sources: BTreeMap<_, _> = baseline.source_bindings.iter()
            .map(|binding| (binding.source_id.as_str(), binding)).collect();
        if bounds != CatalogBounds::PriorToBundled && expected_sources.keys().any(|id| !sources.contains_key(id))
            || sources.iter().any(|(id, source)| {
                expected_sources.get(id).map_or(bounds != CatalogBounds::ExtendBundled, |expected|
                    (&source.path, &source.selector, &source.value) != (&expected.path, &expected.selector, &expected.value))
        }) {
            return Err(invalid());
        }
        for binding in &self.source_bindings {
            if !catalog_id(&binding.source_id) || !catalog_path(&binding.path) || binding.path.contains('{')
                || !matches!(binding.path.split('/').next(), Some("architecture" | "apps" | "crates" | "core" | "components"))
                || binding.path.split('/').any(|part| matches!(part, "tests" | "fixtures" | "data" | "runtime_state" | "node_modules" | "target"))
                || !catalog_source_selector(&binding.selector) || !lower_hex(&binding.sha256, 64)
                || binding.selector == TAURI_PERSISTENCE_SELECTOR
                    && (binding.source_id != "s0005" || binding.path != TAURI_PERSISTENCE_PATH) { return Err(invalid()); }
            if let Some(value) = &binding.value {
                let values = value.as_array().cloned().unwrap_or_else(|| vec![value.clone()]);
                if values.is_empty() || !(values.iter().all(|item| item.as_str().is_some_and(|value| !value.is_empty() && value.len() <= 128))
                    || values.iter().all(|item| item.as_u64().is_some_and(|value| value > 0 && value <= u32::MAX as u64))) { return Err(invalid()); }
            }
        }
        let mut used = BTreeSet::new();
        let refs = |values: &[String], nonempty: bool, used: &mut BTreeSet<String>| {
            if !sorted_unique(values, nonempty) || values.iter().any(|value| !sources.contains_key(value.as_str())) { return false; }
            used.extend(values.iter().cloned()); true
        };
        for root in &self.roots {
            if !catalog_path(&root.path_template) || !refs(&root.construction_sources, true, &mut used) { return Err(invalid()); }
        }
        let actual: BTreeMap<_, _> = self.owners.iter().flat_map(|owner| owner.leaves.iter()
            .map(move |leaf| (format!("{}/{}", owner.owner, leaf.leaf_id), leaf))).collect();
        let expected: BTreeMap<_, _> = baseline.owners.iter().flat_map(|owner| owner.leaves.iter()
            .map(move |leaf| (format!("{}/{}", owner.owner, leaf.leaf_id), leaf))).collect();
        if bounds != CatalogBounds::PriorToBundled && expected.keys().any(|id| !actual.contains_key(id)) {
            return Err(invalid());
        }
        for owner in &self.owners {
            if !catalog_id(&owner.owner) || owner.leaves.len() > 256
                || !sorted_unique(&owner.leaves.iter().map(|leaf| &leaf.leaf_id).collect::<Vec<_>>(), true) { return Err(invalid()); }
            let by_id: BTreeMap<_, _> = owner.leaves.iter().map(|leaf| (leaf.leaf_id.as_str(), leaf)).collect();
            for leaf in &owner.leaves {
                let original = expected.get(&format!("{}/{}", owner.owner, leaf.leaf_id));
                if !catalog_id(&leaf.leaf_id) || original.map_or(bounds != CatalogBounds::ExtendBundled, |original|
                    leaf.scope_binding != original.scope_binding || leaf.parent != original.parent || leaf.dependencies != original.dependencies
                    || leaf.admission_status != original.admission_status || leaf.preservation != original.preservation
                    || leaf.root_binding != original.root_binding
                    || leaf.writer_bindings != original.writer_bindings || leaf.reader_bindings != original.reader_bindings
                    || leaf.codec_bindings != original.codec_bindings || leaf.probe_binding.reader_bindings != original.probe_binding.reader_bindings
                    || !leaf.format_descriptor.same_shape(&original.format_descriptor))
                    || !matches!(leaf.admission_status.as_str(), "same_contract_only" | "not_composed")
                    || !self.roots.iter().any(|root| root.root_id == leaf.root_binding.root_id)
                    || !SCOPES.contains(&leaf.scope_binding.as_str()) || !PRESERVATION.contains(&leaf.preservation.as_str())
                    || !sorted_unique(&leaf.root_binding.paths, true) || leaf.root_binding.paths.iter().any(|path| !catalog_path(path))
                    || !refs(&leaf.root_binding.construction_sources, true, &mut used)
                    || !refs(&leaf.writer_bindings, !matches!(leaf.preservation.as_str(), "portable_import" | "historical_readonly"), &mut used)
                    || !refs(&leaf.reader_bindings, true, &mut used) || !refs(&leaf.codec_bindings, true, &mut used)
                    || !leaf.format_descriptor.validate(&sources, &mut used, 0)
                    || !sorted_unique(&leaf.dependencies, false)
                    || leaf.dependencies.iter().any(|dependency| dependency.strip_prefix("root:").is_none_or(|root|
                        !self.roots.iter().any(|entry| entry.root_id == root))
                        && dependency.strip_prefix("leaf:").is_none_or(|key| !actual.contains_key(key)))
                    || !refs(&leaf.probe_binding.reader_bindings, true, &mut used)
                    || leaf.probe_binding.runtime_status != "not_runtime_verified" || leaf.probe_binding.gap.is_empty()
                    || leaf.probe_binding.gap.len() > 512 { return Err(invalid()); }
                let mut seen = BTreeSet::from([leaf.leaf_id.as_str()]);
                let mut parent = leaf.parent.as_deref();
                while let Some(id) = parent {
                    if !seen.insert(id) { return Err(invalid()); }
                    parent = by_id.get(id).ok_or_else(invalid)?.parent.as_deref();
                }
            }
        }
        if used.len() != sources.len() { return Err(invalid()); }
        Ok(())
    }

    fn admits_a07_empty_meme_transition(&self, previous: &Self) -> MaintenanceResult<bool> {
        self.validate()?;
        previous.validate_profile(true, false, false)?;
        let bundled = Self::bundled()?;
        let target_meme = self.owners.iter().find(|owner| owner.owner == "beichen.memes");
        let bundled_meme = bundled.owners.iter().find(|owner| owner.owner == "beichen.memes");
        if target_meme != bundled_meme
            || self.schema_version != previous.schema_version || self.product != previous.product
            || self.coverage_profile != previous.coverage_profile || self.roots != previous.roots
            || previous.source_bindings.len() + 1 != self.source_bindings.len()
            || previous.owners.len() != self.owners.len() {
            return Ok(false);
        }
        for identifier in ["s0005", "s0071", "s0247", "s0252", "s0253", "s0303"] {
            if self.source_bindings.iter().find(|source| source.source_id == identifier)
                != bundled.source_bindings.iter().find(|source| source.source_id == identifier) { return Ok(false); }
        }
        let Some(version) = self.source_bindings.iter().find(|source| source.source_id == "s0303") else { return Ok(false); };
        if version.value != Some(serde_json::json!(1)) { return Ok(false); }
        let targets = self.source_bindings.iter().filter(|source| source.source_id != "s0303");
        if previous.source_bindings.iter().zip(targets).any(|(old, new)| {
            if old.source_id == "s0005" { !is_a07_webview_source(old) || !is_a07_webview_projection(new) }
            else if old.source_id == "s0071" { !is_a07_meme_source(old) || new.source_id != "s0071" }
            else if matches!(old.source_id.as_str(), "s0247" | "s0252" | "s0253") { !is_a07_approval_source_transition(old, new) }
            else { old != new }
        }) { return Ok(false); }
        for (old, new) in previous.owners.iter().zip(&self.owners) {
            if old.owner != "beichen.memes" {
                if old != new { return Ok(false); }
                continue;
            }
            if new.owner != "beichen.memes" || old.leaves.len() != new.leaves.len() { return Ok(false); }
            for (before, after) in old.leaves.iter().zip(&new.leaves) {
                if before.leaf_id != "catalog-and-json" {
                    if before != after { return Ok(false); }
                    continue;
                }
                // Enumerate the only admitted leaf difference; do not rewrite the old catalogue into a new one.
                if after.leaf_id != before.leaf_id || before.format_descriptor != PersistentFormatDescriptor::UnversionedCodec
                    || before.parent != after.parent || before.root_binding != after.root_binding
                    || before.scope_binding != after.scope_binding || before.writer_bindings != after.writer_bindings
                    || before.reader_bindings != after.reader_bindings || before.codec_bindings != after.codec_bindings
                    || before.dependencies != after.dependencies || before.preservation != after.preservation
                    || before.admission_status != after.admission_status || before.probe_binding != after.probe_binding {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidecarSchemaMatrix {
    pub schema_version: u32,
    pub families: Vec<SidecarSchemaFamily>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidecarSchemaFamily {
    pub owner: String,
    pub engine: String,
    pub schema_name: String,
    pub target_version: u32,
}

impl SidecarSchemaMatrix {
    fn validate(&self) -> MaintenanceResult<()> {
        let expected: &[(&str, &str, &str)] = match self.schema_version {
            // Old sealed inventories remain readable, not admissible as a new baseline.
            1 => &[
                ("beichen.runtime_state", "sqlite", "runtime_state"),
                ("yichen.personal_pixel_room", "sqlite", "personal_pixel_room"),
            ],
            2 => &[
                ("beichen.runtime_state", "sqlite", "runtime_state"),
                ("yichen.component_instance_metadata", "json", "component_instance_metadata"),
                ("yichen.component_user_data.document", "chunked_files", "document"),
                ("yichen.multimedia", "json", "playlists"),
                ("yichen.notebook", "sqlite", "notebook"),
                ("yichen.personal_pixel_room", "sqlite", "personal_pixel_room"),
                ("yichen.research_reader", "json", "research_reader_state"),
                ("yichen.transfer.conversation_receive_cache", "json", "receive_cache"),
                ("yichen.transfer.conversation_submitted_media", "json", "submitted_media"),
            ],
            _ => return Err("maintenance.package_support_declaration_invalid".into()),
        };
        if self.families.len() != expected.len() {
            return Err("maintenance.package_support_declaration_invalid".into());
        }
        for (family, &(owner, engine, schema_name)) in self.families.iter().zip(expected) {
            if family.owner != owner || family.engine != engine
                || family.schema_name != schema_name || family.target_version == 0 {
                return Err("maintenance.package_support_declaration_invalid".into());
            }
        }
        Ok(())
    }
}

impl MaintenanceSupport {
    fn validate_sidecar_declaration(&self) -> MaintenanceResult<()> {
        self.validate_sidecar_profile(false, false, false)
    }

    fn validate_sidecar_profile(&self, legacy_a07: bool, reviewed_a08: bool, reviewed_managed: bool) -> MaintenanceResult<()> {
        match (self.schema_version, &self.sidecar_schema_matrix, &self.persistent_owner_catalog) {
            // Parse and verify old sealed inventory without synthesizing a family.
            (1, None, None) => Ok(()),
            (2, Some(matrix), None) => matrix.validate(),
            (3, Some(matrix), Some(catalog)) if matrix.schema_version == 2 => { matrix.validate()?; catalog.validate_profile(legacy_a07, reviewed_a08, reviewed_managed) },
            _ => Err("maintenance.package_support_declaration_invalid".into()),
        }
    }

    fn validate_forward_declaration(&self, bounds: CatalogBounds) -> MaintenanceResult<()> {
        match (self.schema_version, &self.sidecar_schema_matrix, &self.persistent_owner_catalog) {
            (3, Some(matrix), Some(catalog)) if matrix.schema_version == 2 => {
                matrix.validate()?;
                catalog.validate_bundled_bounds(bounds)
            }
            _ => Err("maintenance.package_support_declaration_invalid".into()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseActivation {
    pub schema_version: u32,
    pub startup_protocol: u32,
    pub maintenance_policy: String,
    pub selection: String,
    pub validated_from_build_ids: Vec<String>,
}

impl ReleaseActivation {
    fn validate(&self) -> MaintenanceResult<()> {
        let mut seen = BTreeSet::new();
        if self.schema_version != 1 || !matches!(self.startup_protocol, 1 | SHORT_STARTUP_PROTOCOL)
            || self.maintenance_policy != "program_only_no_migration" || self.selection != "whole_release"
            || self.validated_from_build_ids.len() > 128
            || self.validated_from_build_ids.iter().any(|id| !lower_hex(id, 64) || !seen.insert(id)) {
            return Err("maintenance.activation_contract_invalid".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PortableRelease {
    pub schema_version: u32,
    pub product: String,
    pub version: String,
    pub platform: String,
    pub executable: String,
    pub data_directory: String,
    pub distribution: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_role: Option<String>,
    #[serde(default)]
    pub package_profile: Option<String>,
    #[serde(default)]
    pub model_assets: Option<String>,
    #[serde(default)]
    pub temporary_auth_bypass_capable: bool,
    #[serde(default)]
    pub runtime_directories: Vec<String>,
    #[serde(default)]
    pub build_id: Option<String>,
    #[serde(default)]
    pub built_at_utc: Option<String>,
    #[serde(default)]
    pub source_revision: Option<String>,
    #[serde(default)]
    pub maintenance: Option<MaintenanceSupport>,
    #[serde(default)]
    pub activation: Option<ReleaseActivation>,
    #[serde(default)]
    pub program_files: Vec<ReleaseFile>,
    #[serde(skip)]
    manifest_sha256: Option<String>,
}

impl PortableRelease {
    pub fn has_detached_builtin_models(&self) -> bool {
        self.program_files.iter().any(|row| row.path == builtin_models::CATALOG)
    }

    pub(crate) fn startup_protocol(&self) -> Option<u32> {
        self.activation.as_ref().map(|activation| activation.startup_protocol)
    }

    pub(crate) fn same_manifest(&self, other: &Self) -> bool {
        self.manifest_sha256.is_some() && self.manifest_sha256 == other.manifest_sha256
    }

    pub(crate) fn manifest_sha256(&self) -> Option<&str> { self.manifest_sha256.as_deref() }

    pub fn read(root: &Path) -> MaintenanceResult<Self> {
        let path = root.join(RELEASE_MANIFEST);
        tree::safe_file(&path)?;
        if fs::metadata(&path).map_err(|_| "maintenance.manifest_unreadable")?.len()
            > MAX_MANIFEST_BYTES
        {
            return Err("maintenance.manifest_too_large".into());
        }
        let bytes = fs::read(path).map_err(|_| "maintenance.manifest_unreadable")?;
        Self::decode_manifest(&bytes)
    }

    pub(crate) fn decode_manifest(bytes: &[u8]) -> MaintenanceResult<Self> {
        if bytes.len() as u64 > MAX_MANIFEST_BYTES { return Err("maintenance.manifest_too_large".into()); }
        let mut release: Self = serde_json::from_slice(bytes)
            .map_err(|_| "maintenance.manifest_invalid")?;
        release.manifest_sha256 = Some(format!("{:x}", Sha256::digest(bytes)));
        release.validate_header()?;
        Ok(release)
    }

    fn validate_header(&self) -> MaintenanceResult<()> {
        if !matches!(self.schema_version, 1 | 2)
            || self.product != "\u{6613}\u{8fb0}"
            || Version::parse(&self.version).is_err()
            || self.platform != "windows-x86_64"
            || self.executable != "yichen.exe"
            || self.data_directory != "data"
            || self.runtime_directories.iter().any(|path| path.split(['/', '\\']).next()
                .is_some_and(tree::is_resource_data_name))
            || !matches!(self.distribution.as_str(), "portable-release" | "portable-test-candidate")
            || match (self.release_channel.as_deref(), self.release_role.as_deref(), self.package_profile.as_deref()) {
                (Some("internal"), Some("baseline" | "update" | "upgrade_probe"), Some("internal")) =>
                    self.distribution != "portable-release" || self.temporary_auth_bypass_capable,
                (None, None, Some("internal")) => true,
                (None, None, _) => false,
                _ => true,
            }
        {
            return Err("maintenance.manifest_invalid".into());
        }
        Ok(())
    }

    pub fn validate_update_package(&self) -> MaintenanceResult<()> {
        self.validate_update_package_profile(false, false)
    }

    fn exact_a07_source(&self) -> bool {
        self.build_id.as_deref() == Some(A07_BUILD_ID)
            && self.manifest_sha256.as_deref() == Some(A07_MANIFEST_SHA256)
    }

    pub(crate) fn validate_previous_package(&self) -> MaintenanceResult<()> {
        self.validate_update_package_profile(true, false)
    }

    // The candidate's own, newer validator may be completing or recovering the
    // same reviewed edge. Only that exact edge may read a pre-extension catalog.
    fn validate_forward_previous_package(&self) -> MaintenanceResult<()> {
        self.validate_update_package_profile(true, true)
    }

    fn validate_previous_support(&self, support: &MaintenanceSupport) -> MaintenanceResult<()> {
        if local_026::validate_archived_source(self, support)?
            || local_020_to_021::validate_archived_source(self, support)?
            || local_021_to_022::validate_archived_source(self, support)?
            || p17_bootstrap::validate_previous_source_support(self, support)? {
            return Ok(());
        }
        support.validate_sidecar_profile(self.exact_a07_source(),
            a08_reviewed_20261104::exact_source(self) || short_reviewed::exact_source(self),
            managed_reviewed::exact_t13_source(self))
    }

    fn validate_update_package_profile(&self, previous: bool, reviewed_predecessor: bool) -> MaintenanceResult<()> {
        self.validate_header()?;
        let support = self.maintenance.as_ref()
            .ok_or("maintenance.package_support_declaration_missing")?;
        let declaration = if previous {
            if !reviewed_predecessor && local_023_to_024::validate_archived_source(self, support)? {
                // Permit readback of the exact old package, not a general forward declaration.
                Ok(())
            } else { self.validate_previous_support(support) }
        } else { support.validate_sidecar_declaration() };
        if let Err(error) = declaration {
            if error != "maintenance.package_support_declaration_invalid" {
                return Err(error);
            }
            if p17_bootstrap::forward_codec_review::carries_review(self)
                && support.validate_forward_declaration(CatalogBounds::ExtendBundled).is_ok() {
                // Inventory validation alone is not an admission decision:
                // the transition must verify the exact source and review hash.
            } else if reviewed_predecessor {
                support.validate_forward_declaration(CatalogBounds::PriorToBundled)?;
            } else {
                return Err(error);
            }
        }
        if self.schema_version != 2
            || !self.build_id.as_deref().is_some_and(|id| lower_hex(id, 64))
            || self.built_at_utc.as_deref().is_none_or(str::is_empty)
            || self.temporary_auth_bypass_capable
            || support.postgres_major_version == 0
            || support.design_layout_version != 5
            || support.helper != HELPER_PATH
            || support.owner_schema_matrix["postgres_major_version"] != support.postgres_major_version
            || support.owner_schema_matrix["schema_version"] != 1
            || support.owner_schema_matrix["database_scopes"]["workspace"]["modules"]
                .as_array().is_none_or(Vec::is_empty)
            || self.program_files.is_empty()
            || self.program_files.len() > 250_000
        {
            return Err("maintenance.package_support_declaration_invalid".into());
        }
        if let Some(activation) = &self.activation { activation.validate()?; }
        if self.release_channel.as_deref() == Some("internal") {
            let activation = self.activation.as_ref().ok_or("maintenance.activation_contract_missing")?;
            let sources_empty = activation.validated_from_build_ids.is_empty();
            if (self.release_role.as_deref() == Some("baseline")) != sources_empty {
                return Err("maintenance.internal_release_role_invalid".into());
            }
            if !self.program_files.iter().any(|file| file.path == "release-source-inputs.json") {
                return Err("maintenance.source_inputs_binding_missing".into());
            }
        }
        let detached = self.has_detached_builtin_models();
        let excludes_environments = self.excludes_managed_environment_payload();
        let mut seen = BTreeSet::new();
        for entry in &self.program_files {
            if support.schema_version == 3 && unadmitted_tool_local_path(&entry.path) {
                return Err("maintenance.unadmitted_tool_local_state".into());
            }
            if excludes_environments && unadmitted_managed_environment_path(&entry.path) {
                return Err("maintenance.unadmitted_managed_environment".into());
            }
            if !valid_program_path(&entry.path)
                || !lower_hex(&entry.sha256, 64)
                || !seen.insert(entry.path.to_lowercase())
                || entry.path.eq_ignore_ascii_case(builtin_models::CARRIED)
                || (entry.path.eq_ignore_ascii_case(builtin_models::CATALOG)
                    && (entry.path != builtin_models::CATALOG || !(1..=builtin_models::MAX_CATALOG).contains(&entry.size_bytes)))
                || (detached && builtin_models::stock_path_or_alias(&entry.path))
            {
                return Err("maintenance.program_inventory_invalid".into());
            }
        }
        for required in fast_program::STARTUP_MEMBERS {
            if !seen.contains(required) {
                return Err(format!("maintenance.package_incomplete:{required}"));
            }
        }
        if self.startup_protocol() == Some(SHORT_STARTUP_PROTOCOL) {
            let legacy = LEGACY_DEPENDENCY_SCRIPTS.iter().any(|name| seen.contains(*name));
            for name in REQUIRED_ROOT_SCRIPTS.into_iter().chain(LEGACY_DEPENDENCY_SCRIPTS.into_iter().filter(|_| legacy)) {
                if !self.program_files.iter().any(|entry| entry.path == name && entry.size_bytes > 0) {
                    return Err(format!("maintenance.package_incomplete:{name}"));
                }
            }
        }
        if self.activation.is_some() {
            let mut unsigned = self.clone(); unsigned.build_id = None;
            let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&unsigned)
                .map_err(|_| "maintenance.manifest_invalid")?));
            if self.build_id.as_deref() != Some(digest.as_str()) {
                return Err("maintenance.manifest_build_binding_changed".into());
            }
        }
        Ok(())
    }

    fn excludes_managed_environment_payload(&self) -> bool {
        // Preserve the interpretation of sealed releases before this packaging policy.
        Version::parse(&self.version).is_ok_and(|version| (version.major, version.minor, version.patch) >= (0, 2, 1))
    }

    fn validate_program_directories(&self, directories: &[String]) -> MaintenanceResult<()> {
        if directories.iter().any(|path| builtin_models::root_member(path)) {
            return Err("maintenance.package_contains_user_resources".into());
        }
        if self.maintenance.as_ref().is_some_and(|support| support.schema_version == 3)
            && directories.iter().any(|path| unadmitted_tool_local_path(path)) {
            return Err("maintenance.unadmitted_tool_local_state".into());
        }
        if self.excludes_managed_environment_payload()
            && directories.iter().any(|path| unadmitted_managed_environment_path(path)) {
            return Err("maintenance.unadmitted_managed_environment".into());
        }
        Ok(())
    }

    pub fn verify_program(&self, root: &Path) -> MaintenanceResult<()> {
        crate::installer_upgrade::progress::activity("counting");
        tree::reject_resource_payload(root)?;
        self.verify_full_inventory(root, tree::inventory(root, false)?, false)
    }

    /// Read-only stock verification of a fresh, flat installation. Never use
    /// this to decide whether a user's retained models need to be repaired.
    pub fn verify_fresh_install(&self, root: &Path) -> MaintenanceResult<()> {
        if !self.has_detached_builtin_models() { return self.verify_program(root); }
        crate::installer_upgrade::progress::activity("counting");
        fast_program::reject_fresh_install_data(root)?;
        let mut models = builtin_models::read_catalog(self, root)?;
        for row in &mut models {
            let relative = builtin_models::stable_relative(&row.path).ok_or("maintenance.builtin_models.catalog_invalid")?;
            row.path = format!("{}/{relative}", builtin_models::ROOT);
        }
        let mut inventory = tree::inventory(root, false)?;
        let mut expected_directories = BTreeSet::new();
        for model in &models {
            let mut current = model.path.as_str();
            while let Some((parent, _)) = current.rsplit_once('/') {
                expected_directories.insert(parent);
                current = parent;
            }
        }
        if !inventory.directories.iter().map(String::as_str).filter(|path| builtin_models::root_member(path))
            .eq(expected_directories) {
            return Err("maintenance.program_tree_not_exact".into());
        }
        inventory.directories.retain(|path| !builtin_models::root_member(path));
        self.verify_inventory_observed(root, &inventory, false, false, false, &models, |_, _| {})
    }

    #[cfg(all(test, windows))]
    pub(crate) fn manifest_sha256_for_copy_fixture(&self) -> Option<&str> {
        self.manifest_sha256.as_deref()
    }

    #[cfg(all(test, windows))]
    pub(crate) fn verify_program_inventory_for_copy_fixture(&self, root: &Path, inventory: tree::TreeInventory) -> MaintenanceResult<()> {
        tree::reject_resource_payload(root)?;
        self.verify_full_inventory(root, inventory, false)
    }

    pub(crate) fn verify_installed_program(&self, root: &Path) -> MaintenanceResult<()> {
        crate::installer_upgrade::progress::activity("counting");
        self.verify_inventory_observed(root, &tree::payload_inventory(root)?, true, true, false, &[], |_, _| {})
    }

    pub(crate) fn verify_installed_program_for_update(&self, root: &Path, installation: &Path, detach_legacy: bool) -> MaintenanceResult<()> {
        crate::installer_upgrade::progress::activity("counting");
        self.verify_inventory_observed(root, &tree::installed_program_inventory(root, installation, false)?, true, true,
            detach_legacy, &[], |_, _| {})
    }

    pub(crate) fn verify_previous_program(&self, root: &Path) -> MaintenanceResult<()> {
        crate::installer_upgrade::progress::activity("counting");
        tree::reject_resource_payload(root)?;
        self.verify_inventory(root, tree::inventory(root, false)?, true)
    }

    fn verify_inventory(&self, root: &Path, inventory: tree::TreeInventory, previous: bool) -> MaintenanceResult<()> {
        self.verify_inventory_observed(root, &inventory, previous, true, false, &[], |_, _| {})
    }

    fn verify_full_inventory(&self, root: &Path, inventory: tree::TreeInventory, previous: bool) -> MaintenanceResult<()> {
        let models = if self.has_detached_builtin_models() { builtin_models::read_catalog(self, root)? } else { Vec::new() };
        self.verify_inventory_observed(root, &inventory, previous, false, false, &models, |_, _| {})
    }

    pub(crate) fn verified_previous_snapshot(&self, root: &Path) -> MaintenanceResult<(Vec<ReleaseFile>, Vec<String>)> {
        crate::installer_upgrade::progress::activity("counting");
        tree::reject_resource_payload(root)?;
        self.verified_snapshot_from(root, tree::inventory(root, false)?)
    }

    fn verified_snapshot_from(&self, root: &Path, inventory: tree::TreeInventory) -> MaintenanceResult<(Vec<ReleaseFile>, Vec<String>)> {
        let mut sealed = BTreeMap::new();
        self.verify_inventory_observed(root, &inventory, true, true, false, &[], |entry, hash| {
            sealed.insert(entry.path.to_lowercase(), (entry.size_bytes, hash));
        })?;
        let mut manifest_verified = false;
        let mut files = Vec::with_capacity(inventory.files.len());
        for file in inventory.files {
            let key = file.path.to_lowercase();
            let sha256 = match sealed.remove(&key) {
                Some((size, sha256)) if size == file.size_bytes => sha256,
                None if matches!(key.as_str(), RELEASE_MANIFEST | "sha256sums.txt") || builtin_models::detached_member(self, &file.path) => {
                    let sha256 = sha256_file(&root.join(&file.path))?;
                    if key == RELEASE_MANIFEST {
                        if self.manifest_sha256() != Some(sha256.as_str()) { return Err("maintenance.backup_manifest_changed".into()); }
                        manifest_verified = true;
                    }
                    sha256
                }
                _ => return Err("maintenance.program_tree_not_exact".into()),
            };
            files.push(ReleaseFile { path: file.path, size_bytes: file.size_bytes, sha256 });
        }
        if !manifest_verified { return Err("maintenance.backup_manifest_changed".into()); }
        Ok((files, inventory.directories))
    }

    fn verify_inventory_observed(&self, root: &Path, inventory: &tree::TreeInventory, previous: bool,
        installed: bool, detach_legacy: bool, models: &[ReleaseFile],
        mut observed: impl FnMut(&ReleaseFile, String)) -> MaintenanceResult<()> {
        if previous { self.validate_previous_package()?; }
        else { self.validate_update_package()?; }
        self.validate_program_directories(&inventory.directories)?;
        let optional = |path: &str| installed && builtin_models::optional_installed_member(self, path, detach_legacy);
        let actual: BTreeSet<_> = inventory.files.iter().filter(|entry| !optional(&entry.path))
            .map(|entry| entry.path.to_lowercase())
            .filter(|path| !matches!(path.as_str(), RELEASE_MANIFEST | "sha256sums.txt"))
            .collect();
        let sealed = || self.program_files.iter().chain(models).filter(|entry| !optional(&entry.path));
        let expected: BTreeSet<_> = sealed()
            .map(|entry| entry.path.to_lowercase()).collect();
        if actual != expected {
            return Err("maintenance.program_tree_not_exact".into());
        }
        use crate::installer_upgrade::progress;
        let total = sealed().try_fold(0u64, |bytes, entry| bytes.checked_add(entry.size_bytes));
        if let Some(total) = total { progress::work(expected.len() as u64, total); }
        for entry in sealed() {
            let path = root.join(&entry.path);
            tree::safe_file(&path)?;
            if fs::metadata(&path).map_err(|_| "maintenance.program_file_unreadable")?.len() != entry.size_bytes {
                return Err(format!("maintenance.program_file_changed:{}", entry.path));
            }
            let sha256 = sha256_file_observed(&path, |bytes| progress::advance(0, bytes))?;
            if sha256 != entry.sha256 { return Err(format!("maintenance.program_file_changed:{}", entry.path)); }
            observed(entry, sha256);
            progress::advance(1, 0);
        }
        Ok(())
    }

    pub fn seal(root: &Path, built_at_utc: String, source_revision: Option<String>) -> MaintenanceResult<Self> {
        Self::seal_with_compatibility(root, built_at_utc, source_revision, Vec::new())
    }

    pub fn seal_with_compatibility(root: &Path, built_at_utc: String, source_revision: Option<String>,
        validated_from_build_ids: Vec<String>) -> MaintenanceResult<Self> {
        Self::seal_with_startup_protocol(root, built_at_utc, source_revision, validated_from_build_ids, 1)
    }

    pub fn seal_with_startup_protocol(root: &Path, built_at_utc: String, source_revision: Option<String>,
        validated_from_build_ids: Vec<String>, startup_protocol: u32) -> MaintenanceResult<Self> {
        tree::reject_resource_payload(root)?;
        let mut release = Self::read(root)?;
        if release.temporary_auth_bypass_capable || built_at_utc.is_empty() {
            return Err("maintenance.release_seal_invalid".into());
        }
        release.schema_version = 2;
        release.built_at_utc = Some(built_at_utc);
        release.source_revision = source_revision;
        release.build_id = None;
        release.activation = Some(ReleaseActivation { schema_version: 1, startup_protocol,
            maintenance_policy: "program_only_no_migration".into(), selection: "whole_release".into(),
            validated_from_build_ids });
        release.maintenance = Some(MaintenanceSupport {
            schema_version: 3, postgres_major_version: 17, design_layout_version: 5,
            owner_schema_matrix: serde_json::from_str(include_str!("../../../architecture/release_schema_matrix.json"))
                .map_err(|_| "maintenance.owner_matrix_invalid")?, helper: HELPER_PATH.into(),
            sidecar_schema_matrix: Some(serde_json::from_str(include_str!("../../../architecture/sidecar_schema_matrix.json"))
                .map_err(|_| "maintenance.owner_matrix_invalid")?),
            persistent_owner_catalog: Some(PersistentOwnerCatalog::bundled()?.clone()),
        });
        if !release.runtime_directories.iter().any(|path| path == "runtime/maintenance") {
            release.runtime_directories.push("runtime/maintenance".into());
        }
        let inventory = tree::inventory(root, false)?;
        release.validate_program_directories(&inventory.directories)?;
        if inventory.files.iter().any(|file| unadmitted_tool_local_path(&file.path)) {
            return Err("maintenance.unadmitted_tool_local_state".into());
        }
        if release.excludes_managed_environment_payload()
            && inventory.files.iter().any(|file| unadmitted_managed_environment_path(&file.path)) {
            return Err("maintenance.unadmitted_managed_environment".into());
        }
        let detaching = inventory.files.iter().any(|file| file.path == builtin_models::CATALOG);
        let catalog = if detaching {
            let raw = crate::managed::read_bytes(&root.join(builtin_models::CATALOG), builtin_models::MAX_CATALOG)?;
            builtin_models::decode_catalog(&raw)?
        } else { Vec::new() };
        let mut program = Vec::new();
        let mut verified_models = BTreeSet::new();
        for file in inventory.files.into_iter()
            .filter(|file| !file.path.eq_ignore_ascii_case(RELEASE_MANIFEST) && !file.path.eq_ignore_ascii_case("SHA256SUMS.txt")) {
            let sha256 = sha256_file(&root.join(&file.path))?;
            if detaching && builtin_models::stock_path(&file.path) {
                if !catalog.iter().any(|row| row.path == file.path && row.size_bytes == file.size_bytes && row.sha256 == sha256) {
                    return Err(format!("maintenance.builtin_models.stock_file_changed:{}", file.path));
                }
                verified_models.insert(file.path);
            } else {
                program.push(ReleaseFile { sha256, path: file.path, size_bytes: file.size_bytes });
            }
        }
        if catalog.len() != verified_models.len() { return Err("maintenance.builtin_models.stock_file_missing".into()); }
        release.program_files = program;
        release.build_id = Some(format!("{:x}", Sha256::digest(serde_json::to_vec(&release)
            .map_err(|_| "maintenance.manifest_invalid")?)));
        release.validate_update_package()?;
        tree::write_json(&root.join(RELEASE_MANIFEST), &release)?;
        Ok(release)
    }

    pub fn validate_program_only_transition(&self, current: &Self) -> MaintenanceResult<()> {
        self.classify_program_only_transition(current).map(|_| ())
    }

    pub(crate) fn classify_program_only_transition(&self, current: &Self) -> MaintenanceResult<ProgramOnlyTransition> {
        if local_026::targets(self) {
            return Err(local_026::REQUIRED.into());
        }
        if local_023_to_024::reserves(current, self) {
            return Err(local_023_to_024::VERIFIED_SETUP_REQUIRED.into());
        }
        if local_021_to_022::reserves(current, self) {
            return Err(local_021_to_022::VERIFIED_SETUP_REQUIRED.into());
        }
        if local_020_to_021::reserves(current, self) {
            return Err(local_020_to_021::VERIFIED_SETUP_REQUIRED.into());
        }
        if p17_bootstrap::exact_archived_target(self)? {
            self.validate_previous_package()?;
        } else {
            self.validate_update_package()?;
        }
        if current.has_detached_builtin_models() && !self.has_detached_builtin_models() {
            return Err("maintenance.builtin_models.boundary_regressed".into());
        }
        let candidate = self.activation.as_ref().ok_or("maintenance.activation_contract_missing")?;
        let previous = current.activation.as_ref().ok_or("maintenance.legacy_layout_requires_installer_conversion")?;
        candidate.validate()?; previous.validate()?;
        if self.release_channel.as_deref() == Some("internal")
            && (current.release_channel.as_deref() != Some("internal")
                || current.release_role.as_deref() == Some("upgrade_probe")) {
            return Err("maintenance.release_channel_not_supported".into());
        }
        let build = current.build_id.as_ref().ok_or("maintenance.current_build_not_sealed")?;
        if !candidate.validated_from_build_ids.contains(build) {
            return Err("maintenance.compatible_combination_not_approved".into());
        }
        let old = current.maintenance.as_ref().ok_or("maintenance.current_owner_contract_missing")?;
        let new = self.maintenance.as_ref().ok_or("maintenance.package_support_declaration_missing")?;
        if let Some(transition) = p17_bootstrap::classify_current_target(current, self, old, new)? {
            return Ok(transition);
        }
        current.validate_previous_support(old)?;
        if old.postgres_major_version != new.postgres_major_version
            || old.design_layout_version != new.design_layout_version
            || old.schema_version != 3 || new.schema_version != 3
            || old.sidecar_schema_matrix.as_ref().map(|matrix| matrix.schema_version) != Some(2)
            || new.sidecar_schema_matrix.as_ref().map(|matrix| matrix.schema_version) != Some(2)
            || old.sidecar_schema_matrix.is_none() || new.sidecar_schema_matrix.is_none()
            || old.sidecar_schema_matrix != new.sidecar_schema_matrix
            || old.persistent_owner_catalog.is_none() || new.persistent_owner_catalog.is_none() {
            return Err("maintenance.owner_migration_requires_supported_validator".into());
        }
        if old.owner_schema_matrix != new.owner_schema_matrix {
            if p17_bootstrap::admits_historical(current, self, old, new)? {
                return Ok(ProgramOnlyTransition::ReviewedP17DeferredServerMigration);
            }
            return Err("maintenance.owner_migration_requires_supported_validator".into());
        }
        if candidate.startup_protocol != previous.startup_protocol {
            if previous.startup_protocol == 1 && candidate.startup_protocol == SHORT_STARTUP_PROTOCOL
                && short_reviewed::exact_source(current) && candidate.validated_from_build_ids == [short_reviewed::SOURCE_BUILD]
            {
                current.validate_previous_package()?;
                let target = new.persistent_owner_catalog.as_ref().ok_or("maintenance.package_support_declaration_missing")?;
                if short_reviewed::admits(target)? { return Ok(ProgramOnlyTransition::ReviewedA09ShortSlots); }
            }
            return Err("maintenance.startup_protocol_transition_not_approved".into());
        }
        if old.persistent_owner_catalog == new.persistent_owner_catalog {
            return Ok(ProgramOnlyTransition::SameContract);
        }
        if managed_reviewed::exact_source(current) && candidate.validated_from_build_ids.len() == 1
            && candidate.validated_from_build_ids.first() == Some(build) {
            current.validate_previous_package()?;
            let target = new.persistent_owner_catalog.as_ref().ok_or("maintenance.package_support_declaration_missing")?;
            let previous = old.persistent_owner_catalog.as_ref().ok_or("maintenance.current_owner_contract_missing")?;
            if managed_reviewed::admits(previous, target)? {
                return Ok(ProgramOnlyTransition::ReviewedManagedStateDeclaration);
            }
        }
        if a08_reviewed_20261104::exact_source(current) && candidate.validated_from_build_ids.len() == 1
            && candidate.validated_from_build_ids[0] == a08_reviewed_20261104::SOURCE_BUILD {
            current.validate_previous_package()?;
            let target = new.persistent_owner_catalog.as_ref().ok_or("maintenance.package_support_declaration_missing")?;
            let previous = old.persistent_owner_catalog.as_ref().ok_or("maintenance.current_owner_contract_missing")?;
            if a08_reviewed_20261104::admits(previous, target)? {
                return Ok(ProgramOnlyTransition::ReviewedA08CatalogDeclaration);
            }
        }
        if current.exact_a07_source() {
            current.validate_previous_package()?;
            let target = new.persistent_owner_catalog.as_ref().ok_or("maintenance.package_support_declaration_missing")?;
            let previous = old.persistent_owner_catalog.as_ref().ok_or("maintenance.current_owner_contract_missing")?;
            if target.admits_a07_empty_meme_transition(previous)? {
                return Ok(ProgramOnlyTransition::DeferredEmptyMemeInitialization);
            }
        }
        Err("maintenance.owner_migration_requires_supported_validator".into())
    }

    pub(crate) fn verify_replaceable_program(&self, root: &Path) -> MaintenanceResult<()> {
        if self.schema_version == 2 {
            return self.verify_full_inventory(root, tree::inventory(root, false)?, true)
                .map_err(|_| "maintenance.program_extensions_require_manual_preservation".into());
        }
        let sums = root.join("SHA256SUMS.txt");
        tree::safe_file(&sums)?;
        if fs::metadata(&sums).map_err(|_| "maintenance.legacy_inventory_unavailable")?.len() > MAX_MANIFEST_BYTES {
            return Err("maintenance.legacy_inventory_invalid".into());
        }
        let raw = fs::read_to_string(sums).map_err(|_| "maintenance.legacy_inventory_unavailable")?;
        let mut expected = BTreeSet::new();
        let mut entries = Vec::new();
        for line in raw.lines().filter(|line| !line.is_empty()) {
            let (hash, name) = line.split_once("  ").ok_or("maintenance.legacy_inventory_invalid")?;
            if !lower_hex(hash, 64)
                || (!valid_program_path(name) && !name.eq_ignore_ascii_case(RELEASE_MANIFEST))
                || !expected.insert(name.to_lowercase())
            { return Err("maintenance.legacy_inventory_invalid".into()); }
            entries.push((hash, name));
        }
        let actual: BTreeSet<_> = tree::inventory(root, false)?.files.into_iter()
            .map(|file| file.path.to_lowercase()).filter(|name| name != "sha256sums.txt").collect();
        if expected != actual || !expected.contains("yichen.exe") {
            return Err("maintenance.program_extensions_require_manual_preservation".into());
        }
        for (hash, name) in entries {
            if sha256_file(&root.join(name))? != hash {
                return Err("maintenance.program_extensions_require_manual_preservation".into());
            }
        }
        Ok(())
    }
}

pub fn valid_program_path(value: &str) -> bool {
    if value.is_empty() || value.contains(['\\', ':', '\0']) || value.contains("//") {
        return false;
    }
    let path = Path::new(value);
    if path.is_absolute() || path.components().any(|part| !matches!(part, Component::Normal(_))) {
        return false;
    }
    let first = value.split('/').next().unwrap_or_default().to_lowercase();
    if tree::is_resource_data_name(&first) || builtin_models::root_member(value)
        || matches!(first.as_str(), "data" | "runtime_state" | "logs" | "reports" | ".validation" | "backups"
        | "releases" | ".r" | "active-release.json" | "active-release.next.json")
        || value.eq_ignore_ascii_case(RELEASE_MANIFEST)
        || value.eq_ignore_ascii_case("SHA256SUMS.txt")
    {
        return false;
    }
    value.split('/').all(|segment| {
        let stem = segment.split('.').next().unwrap_or_default().to_ascii_lowercase();
        !segment.ends_with(['.', ' ']) && !segment.is_empty()
            && !matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
            && !(stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt"))
                && stem.as_bytes()[3].is_ascii_digit())
            && !segment.contains(['<', '>', '"', '|', '?', '*'])
    })
}

fn unadmitted_tool_local_path(value: &str) -> bool {
    let parts: Vec<_> = value.split('/').map(|part| part.trim_end_matches(['.', ' ']).to_ascii_lowercase()).collect();
    parts.windows(2).any(|pair| pair[0] == "vision_control" && pair[1] == ".runtime")
}

fn unadmitted_managed_environment_path(value: &str) -> bool {
    // Permit sealed interpreters, the Python venv stdlib module, wheel archives,
    // and dependency lock files. Reject actual environment and managed state roots.
    let mut previous = "";
    for (index, part) in value.split('/').map(|part| part.trim_end_matches(['.', ' '])).enumerate() {
        if part.eq_ignore_ascii_case(".venv") || part.eq_ignore_ascii_case("pyvenv.cfg")
            || (index == 0 && part.eq_ignore_ascii_case("deps"))
            || (previous.eq_ignore_ascii_case("deps") && ["env", "py", "work", "probe", "cpu.json", "shared-gpu.json"]
                .iter().any(|name| part.eq_ignore_ascii_case(name)))
            || (part.len() == 15 && part.get(..3).is_some_and(|prefix| prefix.eq_ignore_ascii_case("yc-"))
                && part.as_bytes()[3..].iter().all(u8::is_ascii_hexdigit))
        {
            return true;
        }
        previous = part;
    }
    false
}

pub(crate) fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn sha256_file(path: &Path) -> MaintenanceResult<String> {
    sha256_file_observed(path, |_| {})
}

pub(crate) fn sha256_file_observed(path: &Path, mut observed: impl FnMut(u64)) -> MaintenanceResult<String> {
    let mut file = File::open(path).map_err(|_| "maintenance.file_unreadable")?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|_| "maintenance.file_unreadable")?;
        if read == 0 { break; }
        digest.update(&buffer[..read]);
        observed(read as u64);
    }
    Ok(format!("{:x}", digest.finalize()))
}

#[cfg(test)]
mod catalog_path_tests {
    use super::catalog_path;

    #[test]
    fn catalog_namespace_is_limited_to_the_three_existing_document_paths() {
        for suffix in ["head-0.json", "head-1.json", "chunks/{hash}.bin"] {
            let path = format!(
                "component-user-data/{{component}}/instances/i-{{instance_digest}}/{{namespace}}/{suffix}"
            );
            assert!(catalog_path(&path), "{path}");
        }
        for path in [
            "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-a.json",
            "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/{file}",
            "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/{namespace}/head-0.json",
            "component-user-data/{component}/instances/i-{instance_digest}/{namespace_sha256}/head-0.json",
            "component-user-data/{component}/instances/i-{instance_digest}/{namespace_digest}/head-0.json",
            "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/../head-0.json",
            "other-root/{namespace}/head-0.json",
            "{namespace}",
        ] {
            assert!(!catalog_path(path), "{path}");
        }
        assert!(catalog_path("components/{component}/{file}"));
    }
}

#[cfg(test)]
mod deferred_meme_tests;
