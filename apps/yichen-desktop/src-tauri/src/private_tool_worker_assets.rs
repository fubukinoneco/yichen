//! Native trust for packaged private-tool Workers. Catalog metadata alone is
//! never a sandbox proof: exact embedded bytes and compiled bootstrap templates
//! are checked before a module can authorize its measurement boundary.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::http::{Request, Response, StatusCode, header};
use tauri::utils::assets::AssetKey;

use crate::private_tool_host::PrivateToolBinding;
use crate::private_tool_measurements::PrivateToolMeasurementBoundary;

pub(crate) const PRIVATE_TOOL_WORKER_RUNTIME: &str = "private-tool-classic-worker-v1";
pub(crate) const PRIVATE_TOOL_MODULE_READONLY_WORKER_RUNTIME: &str =
    "private-tool-module-readonly-classic-worker-v1";
pub(crate) const PRIVATE_TOOL_WORKER_CSP_PROFILE: &str = "private-tool-no-ambient-v1";
pub(crate) const PRIVATE_TOOL_WORKER_CSP: &str = "default-src 'none'; script-src 'none'; connect-src 'none'; worker-src 'none'; child-src 'none'; object-src 'none'; base-uri 'none'";

const CATALOG_PATH: &str = "assets/private-tool-workers/catalog.json";
const PREFIX_PATH: &str = "assets/private-tool-workers/bootstrap-prefix.js.txt";
const SUFFIX_PATH: &str = "assets/private-tool-workers/bootstrap-suffix.js.txt";
const WORKER_PATH_PREFIX: &str = "assets/private-tool-workers/";
const TRUSTED_PREFIX: &[u8] = include_bytes!(
    "../../../yichen-desktop-ui/src/platform/private-tool-worker-bootstrap-prefix.js.txt"
);
const TRUSTED_SUFFIX: &[u8] = include_bytes!(
    "../../../yichen-desktop-ui/src/platform/private-tool-worker-bootstrap-suffix.js.txt"
);
const MODULE_READONLY_CATALOG_PATH: &str =
    "assets/private-tool-workers/module-readonly-catalog.json";
const MODULE_READONLY_PREFIX_PATH: &str =
    "assets/private-tool-workers/module-readonly-bootstrap-prefix.js.txt";
const MODULE_READONLY_SUFFIX_PATH: &str =
    "assets/private-tool-workers/module-readonly-bootstrap-suffix.js.txt";
const TRUSTED_MODULE_READONLY_PREFIX: &[u8] = include_bytes!(
    "../../../yichen-desktop-ui/src/platform/private-tool-module-readonly-bootstrap-prefix.js.txt"
);
const TRUSTED_MODULE_READONLY_SUFFIX: &[u8] = include_bytes!(
    "../../../yichen-desktop-ui/src/platform/private-tool-module-readonly-bootstrap-suffix.js.txt"
);

const INVALID: &str = "llm.workbench.private_tool.worker_assets_invalid";
const MISSING: &str = "llm.workbench.private_tool.worker_assets_missing";
const MISMATCH: &str = "llm.workbench.private_tool.worker_assets_mismatch";
const MODULE_MISMATCH: &str = "llm.workbench.private_tool.worker_module_mismatch";
const UNAVAILABLE: &str = "llm.workbench.private_tool.worker_assets_unavailable";
const MAX_CATALOG_BYTES: usize = 2 * 1024 * 1024;
const MAX_MODULE_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOTAL_MODULE_BYTES: usize = 64 * 1024 * 1024;
const MAX_MODULES: usize = 128;
const MAX_SOURCE_FILES: usize = 512;
const MAX_EXPORTS: usize = 256;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerCatalog {
    schema_version: u64,
    runtime_version: String,
    csp_profile: String,
    bootstrap_prefix: AssetDeclaration,
    bootstrap_suffix: AssetDeclaration,
    modules: Vec<ModuleDeclaration>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssetDeclaration {
    path: String,
    sha256: String,
    size_bytes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModuleDeclaration {
    component_id: String,
    module_ref: String,
    worker_path: String,
    worker_sha256: String,
    size_bytes: u64,
    source_graph_sha256: String,
    source_files: Vec<SourceFile>,
    exports: Vec<PrivateToolWorkerExport>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModuleReadonlyWorkerCatalog {
    schema_version: u64,
    runtime_version: String,
    csp_profile: String,
    bootstrap_prefix: AssetDeclaration,
    bootstrap_suffix: AssetDeclaration,
    modules: Vec<ModuleReadonlyDeclaration>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModuleReadonlyDeclaration {
    module_id: String,
    module_ref: String,
    worker_path: String,
    worker_sha256: String,
    size_bytes: u64,
    source_graph_sha256: String,
    source_files: Vec<SourceFile>,
    exports: Vec<PrivateToolWorkerExport>,
}

// Field order is the original build manifest's JSON.stringify(source_files)
// contract, not a different canonical graph-hash formula.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SourceFile {
    path: String,
    sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolWorkerExport {
    package_id: String,
    package_version: u64,
    handler_ref: String,
    host_operation: String,
    export_name: String,
}

impl PrivateToolWorkerExport {
    fn matches(&self, binding: &PrivateToolBinding) -> bool {
        self.package_id == binding.package_id
            && self.package_version == binding.package_version
            && self.handler_ref == binding.handler_ref
            && self.host_operation == binding.host_operation
    }

    fn validate(&self) -> bool {
        slug(&self.package_id, 128)
            && self.package_version > 0
            && reference(&self.handler_ref)
            && reference(&self.host_operation)
            && export_name(&self.export_name)
    }
}

struct VerifiedModule {
    owner: PrivateToolWorkerOwner,
    worker_path: String,
    worker_sha256: String,
    size_bytes: u64,
    source_graph_sha256: String,
    exports: Vec<PrivateToolWorkerExport>,
    bytes: Arc<[u8]>,
}

#[derive(Clone, Serialize)]
#[serde(untagged)]
enum PrivateToolWorkerOwner {
    Component {
        component_id: String,
    },
    ModuleReadonly {
        owner_kind: ModuleReadonlyOwnerKind,
        module_id: String,
    },
}

#[derive(Clone, Serialize)]
enum ModuleReadonlyOwnerKind {
    #[serde(rename = "module_readonly")]
    ModuleReadonly,
}

pub(crate) struct PrivateToolWorkerAssets {
    modules: BTreeMap<(String, String), Arc<VerifiedModule>>,
    module_readonly_modules: BTreeMap<(String, String), Arc<VerifiedModule>>,
    module_readonly_unavailable_reason: Option<&'static str>,
    worker_paths: BTreeMap<String, Arc<[u8]>>,
}

/// Application-owned startup snapshot. Missing private Worker artifacts do not
/// kill unrelated application features, and never fall back to a dev URL.
#[derive(Clone)]
pub(crate) struct DesktopPrivateToolWorkerAssets {
    assets: Option<Arc<PrivateToolWorkerAssets>>,
    unavailable_reason: Option<&'static str>,
}

impl DesktopPrivateToolWorkerAssets {
    pub(crate) fn from_assets<R: tauri::Runtime>(assets: &dyn tauri::Assets<R>) -> Self {
        match PrivateToolWorkerAssets::load(assets) {
            Ok(assets) => Self {
                assets: Some(Arc::new(assets)),
                unavailable_reason: None,
            },
            Err(reason) => Self {
                assets: None,
                unavailable_reason: Some(reason),
            },
        }
    }

    pub(crate) fn snapshot(&self) -> Option<Arc<PrivateToolWorkerAssets>> {
        self.assets.clone()
    }

    pub(crate) fn unavailable_reason(&self) -> Option<&'static str> {
        self.unavailable_reason
    }

    pub(crate) fn module_profile(
        &self,
        component_id: &str,
        module_ref: &str,
        bindings: &[PrivateToolBinding],
    ) -> Result<TrustedPrivateToolWorkerModule, &'static str> {
        self.assets
            .as_ref()
            .ok_or(self.unavailable_reason.unwrap_or(UNAVAILABLE))?
            .module_profile(component_id, module_ref, bindings)
    }

    pub(crate) fn module_readonly_profile(
        &self,
        module_id: &str,
        module_ref: &str,
        bindings: &[PrivateToolBinding],
    ) -> Result<TrustedPrivateToolWorkerModule, &'static str> {
        self.assets
            .as_ref()
            .ok_or(self.unavailable_reason.unwrap_or(UNAVAILABLE))?
            .module_readonly_profile(module_id, module_ref, bindings)
    }
}

/// No Deserialize and no public constructor. Native preparation receives only
/// module_ref; caller JSON cannot manufacture this seal or its exports.
#[derive(Clone, Serialize)]
pub(crate) struct TrustedPrivateToolWorkerModule {
    schema_version: u64,
    runtime_version: &'static str,
    csp_profile: &'static str,
    #[serde(flatten)]
    owner: PrivateToolWorkerOwner,
    module_ref: String,
    worker_path: String,
    worker_sha256: String,
    size_bytes: u64,
    source_graph_sha256: String,
    exports: Vec<PrivateToolWorkerExport>,
    #[serde(skip)]
    bindings: Vec<PrivateToolBinding>,
    #[serde(skip)]
    verified_module: Arc<VerifiedModule>,
}

impl TrustedPrivateToolWorkerModule {
    pub(crate) fn require_component_owner(&self, component_id: &str) -> Result<(), &'static str> {
        match &self.owner {
            PrivateToolWorkerOwner::Component {
                component_id: original,
            } if original == component_id => Ok(()),
            _ => Err(MODULE_MISMATCH),
        }
    }

    pub(crate) fn require_module_readonly_owner(
        &self,
        module_id: &str,
    ) -> Result<(), &'static str> {
        match &self.owner {
            PrivateToolWorkerOwner::ModuleReadonly {
                module_id: original,
                ..
            } if original == module_id => Ok(()),
            _ => Err(MODULE_MISMATCH),
        }
    }

    pub(crate) fn boundary_for(
        &self,
        binding: &PrivateToolBinding,
    ) -> Result<PrivateToolMeasurementBoundary, &'static str> {
        self.export_name(binding)?;
        let review_ref = format!(
            "worker:{}:{}",
            PRIVATE_TOOL_WORKER_CSP_PROFILE, self.worker_sha256
        );
        Ok(match &self.owner {
            PrivateToolWorkerOwner::Component { .. } => {
                PrivateToolMeasurementBoundary::ReviewedLocalUserDataV1 {
                    binding: binding.clone(),
                    review_ref,
                }
            }
            PrivateToolWorkerOwner::ModuleReadonly { .. } => {
                PrivateToolMeasurementBoundary::ReviewedLocalReadonlyInputV1 {
                    binding: binding.clone(),
                    review_ref,
                }
            }
        })
    }

    pub(crate) fn export_name(&self, binding: &PrivateToolBinding) -> Result<&str, &'static str> {
        if !self.bindings.contains(binding) || self.verified_module.bytes.is_empty() {
            return Err(MODULE_MISMATCH);
        }
        self.exports
            .iter()
            .find(|export| export.matches(binding))
            .map(|export| export.export_name.as_str())
            .ok_or(MODULE_MISMATCH)
    }
}

impl PrivateToolWorkerAssets {
    /// Re-enter the original native verifier with this installed package's
    /// immutable leaves. The returned bytes are not a global asset registry or
    /// an execution grant; the caller must retain the original owner/version pin.
    pub(crate) fn from_verified_runtime_package(
        package: &yichen_components::VerifiedComponentRuntimePackage,
    ) -> Result<Option<Self>, &'static str> {
        let descriptor = package.descriptor();
        let Some(tools) = &descriptor.private_tools else {
            return Ok(None);
        };
        let declaration = |path: &str| -> Result<serde_json::Value, &'static str> {
            let asset = descriptor
                .assets
                .iter()
                .find(|asset| asset.path == path)
                .ok_or(MISSING)?;
            Ok(serde_json::json!({
                "path": asset.path,
                "sha256": asset.sha256,
                "size_bytes": asset.size_bytes,
            }))
        };
        let modules = tools
            .modules
            .iter()
            .map(|module| {
                serde_json::json!({
                    "component_id": descriptor.component_id,
                    "module_ref": module.module_ref,
                    "worker_path": module.worker_path,
                    "worker_sha256": module.worker_sha256,
                    "size_bytes": module.size_bytes,
                    "source_graph_sha256": module.source_graph_sha256,
                    "source_files": module.source_files,
                    "exports": module.exports,
                })
            })
            .collect::<Vec<_>>();
        let catalog = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "runtime_version": tools.runtime_version,
            "csp_profile": tools.csp_profile,
            "bootstrap_prefix": declaration(&tools.bootstrap_prefix_path)?,
            "bootstrap_suffix": declaration(&tools.bootstrap_suffix_path)?,
            "modules": modules,
        }))
        .map_err(|_| INVALID)?;
        Self::load_with(|path| {
            if path == CATALOG_PATH {
                Some(catalog.clone())
            } else if path == MODULE_READONLY_CATALOG_PATH {
                // An installed Component package is never a native Module source.
                None
            } else {
                package.asset(path).map(|bytes| bytes.to_vec())
            }
        })
        .map(Some)
    }

    /// Read the actual Assets provider directly. AssetResolver::get is not used:
    /// it can read frontendDist in development and has asset/SPA fallbacks.
    pub(crate) fn load<R: tauri::Runtime>(
        assets: &dyn tauri::Assets<R>,
    ) -> Result<Self, &'static str> {
        Self::load_with(|path| assets.get(&AssetKey::from(path)).map(Cow::into_owned))
    }

    fn load_with(mut get: impl FnMut(&str) -> Option<Vec<u8>>) -> Result<Self, &'static str> {
        let catalog_bytes = get(CATALOG_PATH).ok_or(MISSING)?;
        if catalog_bytes.is_empty() || catalog_bytes.len() > MAX_CATALOG_BYTES {
            return Err(INVALID);
        }
        let catalog: WorkerCatalog = serde_json::from_slice(&catalog_bytes).map_err(|_| INVALID)?;
        if catalog.schema_version != 1
            || catalog.runtime_version != PRIVATE_TOOL_WORKER_RUNTIME
            || catalog.csp_profile != PRIVATE_TOOL_WORKER_CSP_PROFILE
            || catalog.modules.len() > MAX_MODULES
        {
            return Err(INVALID);
        }
        verify_bootstrap(
            &catalog.bootstrap_prefix,
            PREFIX_PATH,
            TRUSTED_PREFIX,
            &mut get,
        )?;
        verify_bootstrap(
            &catalog.bootstrap_suffix,
            SUFFIX_PATH,
            TRUSTED_SUFFIX,
            &mut get,
        )?;
        let mut modules = BTreeMap::new();
        let mut worker_paths: BTreeMap<String, Arc<[u8]>> = BTreeMap::new();
        let mut total_bytes = 0usize;
        for module in catalog.modules {
            validate_module(&module)?;
            let bytes = get(&module.worker_path).ok_or(MISSING)?;
            if bytes.len() > MAX_MODULE_BYTES
                || bytes.len() as u64 != module.size_bytes
                || bytes.len() <= TRUSTED_PREFIX.len() + TRUSTED_SUFFIX.len()
                || !bytes.starts_with(TRUSTED_PREFIX)
                || !bytes.ends_with(TRUSTED_SUFFIX)
                || sha256(&bytes) != module.worker_sha256
                || std::str::from_utf8(&bytes).is_err()
            {
                return Err(MISMATCH);
            }
            let bytes: Arc<[u8]> = Arc::from(bytes);
            if let Some(prior) = worker_paths.get(&module.worker_path) {
                if **prior != *bytes {
                    return Err(MISMATCH);
                }
            } else {
                total_bytes = total_bytes.checked_add(bytes.len()).ok_or(INVALID)?;
                if total_bytes > MAX_TOTAL_MODULE_BYTES {
                    return Err(INVALID);
                }
                worker_paths.insert(module.worker_path.clone(), Arc::clone(&bytes));
            }
            let key = (module.component_id.clone(), module.module_ref.clone());
            if modules
                .insert(
                    key,
                    Arc::new(VerifiedModule {
                        owner: PrivateToolWorkerOwner::Component {
                            component_id: module.component_id,
                        },
                        worker_path: module.worker_path,
                        worker_sha256: module.worker_sha256,
                        size_bytes: module.size_bytes,
                        source_graph_sha256: module.source_graph_sha256,
                        exports: module.exports,
                        bytes,
                    }),
                )
                .is_some()
            {
                return Err(INVALID);
            }
        }
        // A new Module catalog is a separate failure domain from immutable v1 Components.
        let mut module_readonly_modules = BTreeMap::new();
        let module_readonly_unavailable_reason = match Self::load_module_readonly_with(&mut get) {
            Ok((readonly_modules, readonly_paths)) => {
                let extra_bytes = readonly_paths
                    .iter()
                    .filter(|(path, _)| !worker_paths.contains_key(*path))
                    .try_fold(0usize, |total, (_, bytes)| total.checked_add(bytes.len()));
                if extra_bytes
                    .and_then(|extra| total_bytes.checked_add(extra))
                    .is_none_or(|total| total > MAX_TOTAL_MODULE_BYTES)
                    || readonly_paths.iter().any(|(path, bytes)| {
                        worker_paths
                            .get(path)
                            .is_some_and(|prior| **prior != **bytes)
                    })
                {
                    Some(INVALID)
                } else {
                    module_readonly_modules = readonly_modules;
                    worker_paths.extend(readonly_paths);
                    None
                }
            }
            Err(reason) => Some(reason),
        };
        Ok(Self {
            modules,
            module_readonly_modules,
            module_readonly_unavailable_reason,
            worker_paths,
        })
    }

    fn load_module_readonly_with(
        get: &mut impl FnMut(&str) -> Option<Vec<u8>>,
    ) -> Result<
        (
            BTreeMap<(String, String), Arc<VerifiedModule>>,
            BTreeMap<String, Arc<[u8]>>,
        ),
        &'static str,
    > {
        let catalog_bytes = get(MODULE_READONLY_CATALOG_PATH).ok_or(MISSING)?;
        if catalog_bytes.is_empty() || catalog_bytes.len() > MAX_CATALOG_BYTES {
            return Err(INVALID);
        }
        let catalog: ModuleReadonlyWorkerCatalog =
            serde_json::from_slice(&catalog_bytes).map_err(|_| INVALID)?;
        if catalog.schema_version != 1
            || catalog.runtime_version != PRIVATE_TOOL_MODULE_READONLY_WORKER_RUNTIME
            || catalog.csp_profile != PRIVATE_TOOL_WORKER_CSP_PROFILE
            || catalog.modules.len() > MAX_MODULES
        {
            return Err(INVALID);
        }
        verify_bootstrap(
            &catalog.bootstrap_prefix,
            MODULE_READONLY_PREFIX_PATH,
            TRUSTED_MODULE_READONLY_PREFIX,
            get,
        )?;
        verify_bootstrap(
            &catalog.bootstrap_suffix,
            MODULE_READONLY_SUFFIX_PATH,
            TRUSTED_MODULE_READONLY_SUFFIX,
            get,
        )?;
        let mut modules = BTreeMap::new();
        let mut worker_paths: BTreeMap<String, Arc<[u8]>> = BTreeMap::new();
        let mut total_bytes = 0usize;
        for module in catalog.modules {
            validate_program(
                &module.module_id,
                &module.module_ref,
                &module.worker_path,
                &module.worker_sha256,
                module.size_bytes,
                &module.source_graph_sha256,
                &module.source_files,
                &module.exports,
            )?;
            let root = format!("tool_packages/modules/{}/", module.module_id);
            if module
                .source_files
                .iter()
                .any(|file| !file.path.starts_with(&root))
            {
                return Err(INVALID);
            }
            let bytes = get(&module.worker_path).ok_or(MISSING)?;
            if bytes.len() > MAX_MODULE_BYTES
                || bytes.len() as u64 != module.size_bytes
                || bytes.len()
                    <= TRUSTED_MODULE_READONLY_PREFIX.len() + TRUSTED_MODULE_READONLY_SUFFIX.len()
                || !bytes.starts_with(TRUSTED_MODULE_READONLY_PREFIX)
                || !bytes.ends_with(TRUSTED_MODULE_READONLY_SUFFIX)
                || sha256(&bytes) != module.worker_sha256
                || std::str::from_utf8(&bytes).is_err()
            {
                return Err(MISMATCH);
            }
            let bytes: Arc<[u8]> = Arc::from(bytes);
            if let Some(prior) = worker_paths.get(&module.worker_path) {
                if **prior != *bytes {
                    return Err(MISMATCH);
                }
            } else {
                total_bytes = total_bytes.checked_add(bytes.len()).ok_or(INVALID)?;
                if total_bytes > MAX_TOTAL_MODULE_BYTES {
                    return Err(INVALID);
                }
                worker_paths.insert(module.worker_path.clone(), Arc::clone(&bytes));
            }
            let key = (module.module_id.clone(), module.module_ref);
            if modules
                .insert(
                    key,
                    Arc::new(VerifiedModule {
                        owner: PrivateToolWorkerOwner::ModuleReadonly {
                            owner_kind: ModuleReadonlyOwnerKind::ModuleReadonly,
                            module_id: module.module_id,
                        },
                        worker_path: module.worker_path,
                        worker_sha256: module.worker_sha256,
                        size_bytes: module.size_bytes,
                        source_graph_sha256: module.source_graph_sha256,
                        exports: module.exports,
                        bytes,
                    }),
                )
                .is_some()
            {
                return Err(INVALID);
            }
        }
        Ok((modules, worker_paths))
    }

    pub(crate) fn module_profile(
        &self,
        component_id: &str,
        module_ref: &str,
        bindings: &[PrivateToolBinding],
    ) -> Result<TrustedPrivateToolWorkerModule, &'static str> {
        let module = self
            .modules
            .get(&(component_id.to_owned(), module_ref.to_owned()))
            .ok_or(MODULE_MISMATCH)?;
        Self::profile(module, module_ref, bindings, PRIVATE_TOOL_WORKER_RUNTIME)
    }

    pub(crate) fn module_readonly_profile(
        &self,
        module_id: &str,
        module_ref: &str,
        bindings: &[PrivateToolBinding],
    ) -> Result<TrustedPrivateToolWorkerModule, &'static str> {
        if let Some(reason) = self.module_readonly_unavailable_reason {
            return Err(reason);
        }
        let module = self
            .module_readonly_modules
            .get(&(module_id.to_owned(), module_ref.to_owned()))
            .ok_or(MODULE_MISMATCH)?;
        Self::profile(
            module,
            module_ref,
            bindings,
            PRIVATE_TOOL_MODULE_READONLY_WORKER_RUNTIME,
        )
    }

    fn profile(
        module: &Arc<VerifiedModule>,
        module_ref: &str,
        bindings: &[PrivateToolBinding],
        runtime_version: &'static str,
    ) -> Result<TrustedPrivateToolWorkerModule, &'static str> {
        if bindings.is_empty() || bindings.len() > MAX_EXPORTS {
            return Err(MODULE_MISMATCH);
        }
        let mut selected = Vec::with_capacity(bindings.len());
        let mut unique = BTreeSet::new();
        for binding in bindings {
            if !digest(&binding.package_digest)
                || binding.max_result_bytes == 0
                || !unique.insert(binding_key(binding))
            {
                return Err(MODULE_MISMATCH);
            }
            let export = module
                .exports
                .iter()
                .find(|export| export.matches(binding))
                .ok_or(MODULE_MISMATCH)?;
            selected.push(export.clone());
        }
        Ok(TrustedPrivateToolWorkerModule {
            schema_version: 1,
            runtime_version,
            csp_profile: PRIVATE_TOOL_WORKER_CSP_PROFILE,
            owner: module.owner.clone(),
            module_ref: module_ref.to_owned(),
            worker_path: module.worker_path.clone(),
            worker_sha256: module.worker_sha256.clone(),
            size_bytes: module.size_bytes,
            source_graph_sha256: module.source_graph_sha256.clone(),
            exports: selected,
            bindings: bindings.to_vec(),
            verified_module: Arc::clone(module),
        })
    }
}

fn verify_bootstrap(
    declaration: &AssetDeclaration,
    path: &str,
    compiled: &[u8],
    get: &mut impl FnMut(&str) -> Option<Vec<u8>>,
) -> Result<(), &'static str> {
    if compiled.is_empty()
        || declaration.path != path
        || declaration.size_bytes != compiled.len() as u64
        || declaration.sha256 != sha256(compiled)
    {
        return Err(MISMATCH);
    }
    if get(path).ok_or(MISSING)?.as_slice() != compiled {
        return Err(MISMATCH);
    }
    Ok(())
}

fn validate_module(module: &ModuleDeclaration) -> Result<(), &'static str> {
    validate_program(
        &module.component_id,
        &module.module_ref,
        &module.worker_path,
        &module.worker_sha256,
        module.size_bytes,
        &module.source_graph_sha256,
        &module.source_files,
        &module.exports,
    )
}

fn validate_program(
    owner_id: &str,
    module_ref: &str,
    worker_path: &str,
    worker_sha256: &str,
    size_bytes: u64,
    source_graph_sha256: &str,
    source_files: &[SourceFile],
    exports: &[PrivateToolWorkerExport],
) -> Result<(), &'static str> {
    if !slug(owner_id, 192)
        || !slug(module_ref, 192)
        || !module_ref.starts_with(&format!("{owner_id}."))
        || !digest(worker_sha256)
        || !digest(source_graph_sha256)
        || worker_path != format!("{WORKER_PATH_PREFIX}{worker_sha256}.js")
        || size_bytes == 0
        || size_bytes > MAX_MODULE_BYTES as u64
        || source_files.is_empty()
        || source_files.len() > MAX_SOURCE_FILES
        || exports.is_empty()
        || exports.len() > MAX_EXPORTS
    {
        return Err(INVALID);
    }
    let mut previous: Option<&str> = None;
    for file in source_files {
        if !source_path(&file.path)
            || !digest(&file.sha256)
            || previous.is_some_and(|path| {
                path.encode_utf16().cmp(file.path.encode_utf16()) != std::cmp::Ordering::Less
            })
        {
            return Err(INVALID);
        }
        previous = Some(&file.path);
    }
    if sha256(&serde_json::to_vec(source_files).map_err(|_| INVALID)?) != source_graph_sha256 {
        return Err(MISMATCH);
    }
    let mut unique = BTreeSet::new();
    for export in exports {
        if !export.validate()
            || !unique.insert((
                export.package_id.as_str(),
                export.package_version,
                export.handler_ref.as_str(),
                export.host_operation.as_str(),
            ))
        {
            return Err(INVALID);
        }
    }
    Ok(())
}

/// Returns false without touching unrelated pages, ordinary scripts, or Office
/// Workers. Every reserved private-Worker alias fails closed, even if Tauri's
/// generic asset lookup returned an HTML/SPA fallback.
pub(crate) fn protect_private_tool_worker_response(
    request: &Request<Vec<u8>>,
    response: &mut Response<Cow<'static, [u8]>>,
    assets: Option<&PrivateToolWorkerAssets>,
) -> bool {
    let path = request.uri().path();
    if !private_namespace(path) {
        return false;
    }
    let canonical = request.uri().scheme_str() == Some("tauri")
        && request
            .uri()
            .authority()
            .is_some_and(|authority| authority.as_str() == "localhost")
        && request.uri().query().is_none()
        && path.strip_prefix('/').is_some_and(canonical_worker_path);
    let failure = if !canonical {
        Some((
            StatusCode::BAD_REQUEST,
            "llm.workbench.private_tool.worker_url_invalid",
        ))
    } else if request.method() != tauri::http::Method::GET {
        Some((
            StatusCode::METHOD_NOT_ALLOWED,
            "llm.workbench.private_tool.worker_method_invalid",
        ))
    } else if request.headers().contains_key(header::RANGE) {
        Some((
            StatusCode::BAD_REQUEST,
            "llm.workbench.private_tool.worker_range_forbidden",
        ))
    } else if assets.is_none() {
        Some((StatusCode::SERVICE_UNAVAILABLE, UNAVAILABLE))
    } else {
        let expected =
            assets.and_then(|assets| assets.worker_paths.get(path.trim_start_matches('/')));
        match expected {
            None => Some((
                StatusCode::NOT_FOUND,
                "llm.workbench.private_tool.worker_asset_not_found",
            )),
            Some(expected)
                if response.status() != StatusCode::OK
                    || !javascript_mime(response)
                    || response.body().as_ref() != expected.as_ref() =>
            {
                Some((StatusCode::INTERNAL_SERVER_ERROR, MISMATCH))
            }
            Some(_) => None,
        }
    };
    if let Some((status, code)) = failure {
        *response.status_mut() = status;
        *response.body_mut() = Cow::Owned(format!("{{\"error\":\"{code}\"}}").into_bytes());
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/json; charset=utf-8"),
        );
    } else {
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("text/javascript; charset=utf-8"),
        );
    }
    for name in [
        header::CONTENT_ENCODING,
        header::ETAG,
        header::LAST_MODIFIED,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
        header::LOCATION,
        header::HeaderName::from_static("content-security-policy-report-only"),
    ] {
        response.headers_mut().remove(name);
    }
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        header::HeaderValue::from_static(PRIVATE_TOOL_WORKER_CSP),
    );
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    if let Ok(length) = header::HeaderValue::from_str(&response.body().len().to_string()) {
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, length);
    }
    true
}

fn javascript_mime(response: &Response<Cow<'static, [u8]>>) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "text/javascript" | "application/javascript"
            )
        })
}

fn private_namespace(path: &str) -> bool {
    let decoded = percent_decode_str(path).decode_utf8_lossy();
    [path, decoded.as_ref()].iter().any(|path| {
        path.replace('\\', "/")
            .split('/')
            .any(|part| part.eq_ignore_ascii_case("private-tool-workers"))
    })
}

fn canonical_worker_path(path: &str) -> bool {
    path.strip_prefix(WORKER_PATH_PREFIX)
        .and_then(|path| path.strip_suffix(".js"))
        .is_some_and(digest)
}

fn binding_key(binding: &PrivateToolBinding) -> (&str, u64, &str, &str) {
    (
        &binding.package_id,
        binding.package_version,
        &binding.handler_ref,
        &binding.host_operation,
    )
}

fn source_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 1024
        && !path.starts_with('/')
        && !path.contains(['\\', ':'])
        && !path.chars().any(|value| value.is_control())
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn slug(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.as_bytes()[0].is_ascii_lowercase()
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.-".contains(&byte)
        })
}

fn reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 192
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:@-".contains(&byte))
}

fn export_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !matches!(value, "__proto__" | "prototype" | "constructor")
        && (value.as_bytes()[0].is_ascii_alphabetic() || b"_$".contains(&value.as_bytes()[0]))
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_$".contains(&byte))
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
#[path = "private_tool_worker_assets_tests.rs"]
mod tests;
