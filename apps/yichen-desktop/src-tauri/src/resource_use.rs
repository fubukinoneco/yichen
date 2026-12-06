use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager, State};
use yichen_contracts::{
    BrowserCreateRequest, CommandEnvelope, CommandOutcome, CommandResponseEnvelope,
    ComponentInstanceCreateRequest, ComponentInstanceListRequest, ComponentViewActivateRequest,
    ComponentViewBinding, ErrorCategory, ErrorEnvelope, ErrorSeverity,
    ExternalIndexV2LaunchPreparation, MediaSourceKind, RESOURCE_USE_CONTRACT_VERSION,
    ResourceUseCancelResult, ResourceUseCommitResult, ResourceUseIdRequest,
    ResourceUseInstancePolicy, ResourceUseModuleOpenResult, ResourceUseModuleOpenResultRequest,
    ResourceUseModuleOpenTicket, ResourceUseModuleReferenceOwnership,
    ResourceUseModuleReferenceReleaseRequest, ResourceUseModuleReferenceReleaseResult,
    ResourceUseModuleSource, ResourceUsePhase, ResourceUsePrepareRequest, ResourceUsePrepareResult,
    ResourceUseRoute, ResourceUseSnapshot, ResourceUseStatusResult, ResourceUseTarget,
    Retryability, SafeValue,
};
use yichen_files::{FileAccessScope, FileReferenceLifetime};

use crate::auth::DesktopIdentityState;
use crate::browser::{
    BROWSER_CREATE_COMMAND, BROWSER_RUNTIME_CHANGED_CHANNEL, BROWSER_WINDOW_OPEN_REQUEST_CHANNEL,
    DesktopBrowserState, authenticated_browser_context,
};
use crate::component_host::{
    COMPONENT_INSTANCE_CREATE_COMMAND, COMPONENT_INSTANCE_LIST_COMMAND,
    COMPONENT_VIEW_ACTIVATE_COMMAND, DesktopComponentState,
};
use crate::external_platform::{ExternalPlatformServices, stream_request_headers};
use crate::file_picker::DesktopFilePickerState;
use crate::ipc::{random_hex, unix_time_ms};
use crate::media_source::{DesktopMediaSourceState, NetworkStreamToken};
use crate::mode::DesktopModeState;
use crate::resource_manager::{
    DesktopResourceManagerState, resolve_external_resource_use_source,
    resolve_local_resource_use_source,
};

#[path = "resource_use_media.rs"]
pub(crate) mod media;

pub const RESOURCE_MANAGER_USE_PREPARE_COMMAND: &str = "resource.manager_use_prepare";
pub const RESOURCE_MANAGER_USE_COMMIT_COMMAND: &str = "resource.manager_use_commit";
pub const RESOURCE_MANAGER_USE_CANCEL_COMMAND: &str = "resource.manager_use_cancel";
pub const RESOURCE_MANAGER_USE_STATUS_COMMAND: &str = "resource.manager_use_status";
pub const RESOURCE_MANAGER_USE_MODULE_OPEN_RESULT_COMMAND: &str =
    "resource.manager_use_module_open_result";
pub const RESOURCE_MANAGER_USE_MODULE_REFERENCES_RELEASE_COMMAND: &str =
    "resource.manager_use_module_references_release";
pub const RESOURCE_MANAGER_USE_COMPONENT_PROJECTION_COMMAND: &str =
    "resource.manager_use_component_projection";

const REFERENCE_LEASE_MS: u64 = 4 * 60 * 60 * 1_000;
const NETWORK_TOKEN_LEASE_MS: u64 = 24 * 60 * 60 * 1_000;
const NETWORK_LYRIC_COMMAND_MAX_BYTES: usize = 8 * 1_024;
const RESOURCE_USE_PREPARE_LEASE_MS: u64 = 5 * 60 * 1_000;
const RESOURCE_USE_CLEANUP_RETRY_MS: u64 = 5 * 1_000;
const RESOURCE_USE_LEDGER_MAX_OPERATIONS: usize = 4_096;
const RESOURCE_USE_LEDGER_RETENTION_MS: u64 = 24 * 60 * 60 * 1_000;
const RESOURCE_USE_AGENT_LIST_MAX_OPERATIONS: usize = 50;
const NOTEBOOK_MODULE_ID: &str = "system.notebook";
const NOTEBOOK_PIPELINE_ID: &str = "resource.local.notebook/v1";
const MULTIMEDIA_MODULE_ID: &str = "system.multimedia";

// Route hints only, aligned with the shared document-reader formats and
// document-capabilities tools. Source/content/engine checks decide capabilities.
const NOTEBOOK_LOCAL_FORMATS: &[(&str, &[&str])] = &[
    ("text/plain", &["log", "text", "txt"]),
    ("text/markdown", &["markdown", "md"]),
    ("text/html", &["htm", "html"]),
    ("application/x-fictionbook+xml", &["fb2"]),
    ("application/epub+zip", &["epub"]),
    ("application/pdf", &["pdf"]),
    (
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        &["docm", "docx", "dotx", "dotm"],
    ),
    ("application/msword", &["doc", "dot"]),
    ("application/vnd.ms-works", &["wps"]),
    ("application/x-mobipocket-ebook", &["azw", "azw3", "mobi", "prc"]),
    ("image/apng", &["apng"]),
    ("image/avif", &["avif"]),
    ("image/bmp", &["bmp"]),
    ("image/gif", &["gif"]),
    ("image/vnd.microsoft.icon", &["ico"]),
    ("image/jpeg", &["jpeg", "jpg"]),
    ("image/png", &["png"]),
    ("image/webp", &["webp"]),
    ("application/vnd.comicbook+zip", &["cbz"]),
    ("application/zip", &["zip"]),
    ("application/vnd.yichen.notebook+json", &["ycnote"]),
    ("application/vnd.yichen.office+json", &["ycoffice"]),
    (
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        &["xlsx", "xlsm", "xltx", "xltm"],
    ),
    ("application/vnd.ms-excel", &["xls", "xlt"]),
    ("application/vnd.kingsoft.spreadsheets", &["et", "ett"]),
    (
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        &["pptx", "pptm", "potx", "potm", "ppsx", "ppsm"],
    ),
    ("application/vnd.ms-powerpoint", &["ppt", "pot", "pps"]),
    ("application/vnd.kingsoft.presentation", &["dps", "dpt"]),
];

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
struct ComponentPipeline {
    pipeline_id: String,
    component_id: String,
    tool_id: String,
    capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModulePipeline {
    pipeline_id: String,
    module_id: String,
    mime_type: String,
    capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LocalPipeline {
    Module(ModulePipeline),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResourceUseIntent {
    Open,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PipelineExecutorDescriptor {
    Module { module_id: String },
    Browser,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PipelineDescriptor {
    pipeline_id: String,
    executor: PipelineExecutorDescriptor,
    capabilities: Vec<String>,
}

/// Authoritative route table. Source resolvers produce a descriptor; only this
/// registry maps it to an executor. Adding a future source or format therefore
/// does not add another UI event path.
#[derive(Debug, Clone)]
pub(crate) struct ResourceUsePipelineRegistry {
    pipelines: BTreeMap<String, PipelineDescriptor>,
    local_extensions: BTreeMap<String, Vec<(ResourceUseIntent, String, String)>>,
}

impl ResourceUsePipelineRegistry {
    fn new() -> Result<Self, &'static str> {
        let mut registry = Self {
            pipelines: BTreeMap::new(),
            local_extensions: BTreeMap::new(),
        };
        registry.register(PipelineDescriptor {
            pipeline_id: NOTEBOOK_PIPELINE_ID.to_owned(),
            executor: PipelineExecutorDescriptor::Module {
                module_id: NOTEBOOK_MODULE_ID.to_owned(),
            },
            // Routing is not a source/engine edit-capability decision.
            capabilities: vec!["open".to_owned(), "read".to_owned()],
        })?;
        for pipeline in [
            "resource.local.music/v1",
            "resource.local.video/v1",
            "resource.external.audio/v1",
            "resource.external.video/v1",
        ] {
            registry.register(PipelineDescriptor {
                pipeline_id: pipeline.to_owned(),
                executor: PipelineExecutorDescriptor::Module {
                    module_id: MULTIMEDIA_MODULE_ID.to_owned(),
                },
                capabilities: vec!["open".to_owned(), "play".to_owned()],
            })?;
        }
        for (mime, extensions) in media::LOCAL_MEDIA_FORMATS {
            let pipeline = if mime.starts_with("audio/") {
                "resource.local.music/v1"
            } else {
                "resource.local.video/v1"
            };
            for extension in *extensions {
                registry.register_local_binding(
                    extension,
                    ResourceUseIntent::Open,
                    pipeline,
                    mime,
                )?;
            }
        }
        for (mime_type, extensions) in NOTEBOOK_LOCAL_FORMATS {
            for extension in *extensions {
                registry.register_local_binding(
                    extension,
                    ResourceUseIntent::Open,
                    NOTEBOOK_PIPELINE_ID,
                    mime_type,
                )?;
            }
        }
        registry.register(PipelineDescriptor {
            pipeline_id: "resource.external.web/v1".to_owned(),
            executor: PipelineExecutorDescriptor::Browser,
            capabilities: vec!["open".to_owned(), "navigate".to_owned()],
        })?;
        Ok(registry)
    }

    fn register(&mut self, descriptor: PipelineDescriptor) -> Result<(), &'static str> {
        if self
            .pipelines
            .insert(descriptor.pipeline_id.clone(), descriptor)
            .is_some()
        {
            return Err("resource.use_pipeline_registry_conflict");
        }
        Ok(())
    }

    fn register_local_binding(
        &mut self,
        extension: &str,
        intent: ResourceUseIntent,
        pipeline_id: &str,
        mime_type: &str,
    ) -> Result<(), &'static str> {
        if !self.pipelines.contains_key(pipeline_id) {
            return Err("resource.use_pipeline_registry_unavailable");
        }
        let bindings = self
            .local_extensions
            .entry(extension.to_ascii_lowercase())
            .or_default();
        if bindings
            .iter()
            .any(|(existing_intent, _, _)| *existing_intent == intent)
        {
            return Err("resource.use_pipeline_registry_conflict");
        }
        bindings.push((intent, pipeline_id.to_owned(), mime_type.to_owned()));
        Ok(())
    }

    fn resolve_local(&self, path: &Path) -> Option<LocalPipeline> {
        path.extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase)
            .and_then(|extension| self.local_extensions.get(&extension))
            .and_then(|bindings| {
                bindings
                    .iter()
                    .find(|(intent, _, _)| *intent == ResourceUseIntent::Open)
            })
            .and_then(|(_, pipeline_id, mime_type)| {
                let descriptor = self.pipelines.get(pipeline_id)?;
                let PipelineExecutorDescriptor::Module { module_id } = &descriptor.executor else {
                    return None;
                };
                Some(LocalPipeline::Module(ModulePipeline {
                    pipeline_id: pipeline_id.clone(),
                    module_id: module_id.clone(),
                    mime_type: mime_type.clone(),
                    capabilities: descriptor.capabilities.clone(),
                }))
            })
    }

    fn external_audio(&self) -> Option<ModulePipeline> {
        self.media_module("resource.external.audio/v1", "audio/mpeg")
    }

    fn external_video(&self) -> Option<ModulePipeline> {
        self.media_module("resource.external.video/v1", "video/mp4")
    }

    fn media_module(&self, pipeline_id: &str, mime_type: &str) -> Option<ModulePipeline> {
        let descriptor = self.pipelines.get(pipeline_id)?;
        let PipelineExecutorDescriptor::Module { module_id } = &descriptor.executor else {
            return None;
        };
        Some(ModulePipeline {
            pipeline_id: pipeline_id.to_owned(),
            module_id: module_id.clone(),
            mime_type: mime_type.to_owned(),
            capabilities: descriptor.capabilities.clone(),
        })
    }

    fn external_web(&self) -> Option<&PipelineDescriptor> {
        self.pipelines.get("resource.external.web/v1")
    }
}

#[derive(Debug, Clone)]
enum ResourceUseExecutionPlan {
    Media {
        source: Box<media::MediaUsePlan>,
        instance_policy: ResourceUseInstancePolicy,
        requested_instance_id: Option<String>,
    },
    Module {
        module_id: String,
        source_id: String,
        instance_policy: ResourceUseInstancePolicy,
        requested_instance_id: Option<String>,
        source: Box<ResourceUseLocalModuleSource>,
    },
    Component {
        component_id: String,
        tool_id: String,
        instance_id: String,
        command: Box<ResourceUseComponentCommand>,
        network_stream_token: Box<Option<NetworkStreamToken>>,
        provider_ref: Option<String>,
    },
    Browser {
        url: String,
    },
    Unsupported,
}

#[derive(Debug, Clone)]
struct ResourceUseLocalModuleSource {
    package_root: PathBuf,
    target_path: PathBuf,
    display_name: String,
    mime_type: String,
    source_fence: LocalSourceFence,
}

#[derive(Debug, Clone)]
enum ResourceUseComponentCommand {
    Ready(serde_json::Value),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalSourceFence {
    size_bytes: u64,
    modified_at_unix_nanos: Option<u128>,
    created_at_unix_nanos: Option<u128>,
    #[cfg(windows)]
    windows_creation_time: u64,
    #[cfg(windows)]
    windows_last_write_time: u64,
}

fn local_source_fence(path: &Path) -> Result<LocalSourceFence, &'static str> {
    let metadata = path
        .metadata()
        .map_err(|_| "resource.use_target_unavailable")?;
    if !metadata.is_file() {
        return Err("resource.use_target_not_file");
    }
    let unix_nanos = |time: std::io::Result<std::time::SystemTime>| {
        time.ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos())
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Ok(LocalSourceFence {
            size_bytes: metadata.len(),
            modified_at_unix_nanos: unix_nanos(metadata.modified()),
            created_at_unix_nanos: unix_nanos(metadata.created()),
            windows_creation_time: metadata.creation_time(),
            windows_last_write_time: metadata.last_write_time(),
        })
    }
    #[cfg(not(windows))]
    {
        Ok(LocalSourceFence {
            size_bytes: metadata.len(),
            modified_at_unix_nanos: unix_nanos(metadata.modified()),
            created_at_unix_nanos: unix_nanos(metadata.created()),
        })
    }
}

struct MaterializedComponentCommand {
    command: serde_json::Value,
    read_reference_id: Option<String>,
    write_reference_id: Option<String>,
    reference_expires_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResourceUsePrepareFailure {
    code: &'static str,
    cause_code: Option<&'static str>,
    max_instances: Option<usize>,
}

impl ResourceUsePrepareFailure {
    #[cfg(test)]
    const fn component_capacity(max_instances: usize) -> Self {
        Self {
            code: "component.instance_create_capacity_reached",
            cause_code: None,
            max_instances: Some(max_instances),
        }
    }
}

impl From<&'static str> for ResourceUsePrepareFailure {
    fn from(code: &'static str) -> Self {
        Self {
            code,
            cause_code: None,
            max_instances: None,
        }
    }
}

impl ResourceUsePrepareFailure {
    fn from_external(error: crate::external_platform::ExternalPlatformError) -> Self {
        Self {
            code: error.code,
            cause_code: error.cause_code,
            max_instances: None,
        }
    }

    const fn ledger_error_code(self) -> &'static str {
        match self.cause_code {
            Some(cause_code) => cause_code,
            None => self.code,
        }
    }
}

#[derive(Debug, Clone)]
struct ResourceUseOperation {
    person_id: String,
    workspace_id: String,
    target_key: String,
    identity_epoch: u64,
    preparing: bool,
    prepare_expired: bool,
    cancelling: bool,
    module_references_released: bool,
    module_media_opening: bool,
    module_media_lease: Option<media::ModuleMediaLease>,
    snapshot: ResourceUseSnapshot,
    plan: Option<ResourceUseExecutionPlan>,
    prepare_expires_at_unix_ms: u64,
    cleanup_retry_at_unix_ms: u64,
}

#[derive(Default)]
struct ResourceUseCoordinatorState {
    operations: HashMap<String, ResourceUseOperation>,
    idempotency: HashMap<(String, String, String), String>,
    active_targets: HashMap<(String, String, String), String>,
}

impl ResourceUseCoordinatorState {
    fn release_active_target_if_owned(&mut self, key: &(String, String, String), use_id: &str) {
        if self.active_targets.get(key).map(String::as_str) == Some(use_id) {
            self.active_targets.remove(key);
        }
    }

    fn prune_for_reservation(&mut self, now: u64) {
        let active_ids = self
            .active_targets
            .values()
            .cloned()
            .collect::<HashSet<_>>();
        let mut removable = self
            .operations
            .iter()
            .filter(|(use_id, operation)| {
                !operation.preparing
                    && !operation.cancelling
                    && operation.snapshot.phase != ResourceUsePhase::Committing
                    // A failed cleanup still owns resources, even after logout releases its target.
                    && !(operation.plan.is_some()
                        && matches!(operation.snapshot.phase,
                            ResourceUsePhase::Prepared | ResourceUsePhase::Opening | ResourceUsePhase::Cancelled))
                    && !active_ids.contains(*use_id)
            })
            .map(|(use_id, operation)| {
                (
                    use_id.clone(),
                    operation.snapshot.updated_at_unix_ms,
                    now.saturating_sub(operation.snapshot.updated_at_unix_ms)
                        >= RESOURCE_USE_LEDGER_RETENTION_MS,
                )
            })
            .collect::<Vec<_>>();
        removable.sort_by_key(|(_, updated_at, expired)| (!*expired, *updated_at));
        for (use_id, _, expired) in removable {
            if !expired && self.operations.len() < RESOURCE_USE_LEDGER_MAX_OPERATIONS {
                break;
            }
            self.operations.remove(&use_id);
        }
        let live_ids = self.operations.keys().cloned().collect::<HashSet<_>>();
        self.idempotency
            .retain(|_, use_id| live_ids.contains(use_id));
    }
}

#[derive(Clone)]
pub struct DesktopResourceUseState {
    registry: Arc<ResourceUsePipelineRegistry>,
    shared: Arc<Mutex<ResourceUseCoordinatorState>>,
    reaper_signal: Arc<(Mutex<u64>, Condvar)>,
    identity_transition: Arc<RwLock<()>>,
    identity_epoch: Arc<AtomicU64>,
}

#[allow(clippy::large_enum_variant)]
enum BeginPrepare {
    Existing(ResourceUseSnapshot),
    Reserved(String),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceUseComponentProjectionRequest {
    use_id: String,
    view_id: String,
    logical_desktop_id: String,
    viewport_style_id: String,
}

impl DesktopResourceUseState {
    pub fn new() -> Result<Self, &'static str> {
        Ok(Self {
            registry: Arc::new(ResourceUsePipelineRegistry::new()?),
            shared: Arc::new(Mutex::new(ResourceUseCoordinatorState::default())),
            reaper_signal: Arc::new((Mutex::new(0), Condvar::new())),
            identity_transition: Arc::new(RwLock::new(())),
            identity_epoch: Arc::new(AtomicU64::new(1)),
        })
    }

    fn with_identity_admission<T>(
        &self,
        identity: &DesktopIdentityState,
        person_id: &str,
        workspace_id: &str,
        use_id: &str,
        operation: impl FnOnce() -> Result<T, ResourceUsePrepareFailure>,
    ) -> Result<T, ResourceUsePrepareFailure> {
        let _transition = self
            .identity_transition
            .read()
            .map_err(|_| ResourceUsePrepareFailure::from("resource.use_state_unavailable"))?;
        let (captured_epoch, preparing, expired) =
            {
                let state = self.shared.lock().map_err(|_| {
                    ResourceUsePrepareFailure::from("resource.use_state_unavailable")
                })?;
                let operation = state.operations.get(use_id).ok_or_else(|| {
                    ResourceUsePrepareFailure::from("resource.use_identity_changed")
                })?;
                (
                    operation.identity_epoch,
                    operation.preparing,
                    operation.prepare_expired
                        || unix_time_ms()? >= operation.prepare_expires_at_unix_ms,
                )
            };
        if captured_epoch != self.identity_epoch.load(Ordering::Acquire)
            || identity.authenticated_component_context()?
                != Some((person_id.to_owned(), workspace_id.to_owned()))
        {
            return Err("resource.use_identity_changed".into());
        }
        if !preparing || expired {
            return Err("resource.use_prepare_expired".into());
        }
        operation()
    }

    fn with_current_identity<T>(
        &self,
        identity: &DesktopIdentityState,
        person_id: &str,
        workspace_id: &str,
        expected_epoch: u64,
        operation: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let _transition = self
            .identity_transition
            .read()
            .map_err(|_| "resource.use_state_unavailable")?;
        if expected_epoch != self.identity_epoch.load(Ordering::Acquire)
            || identity.authenticated_component_context()?
                != Some((person_id.to_owned(), workspace_id.to_owned()))
        {
            return Err("resource.use_identity_changed");
        }
        operation()
    }

    fn with_cleanup_transition<T>(
        &self,
        operation: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let _transition = self
            .identity_transition
            .read()
            .map_err(|_| "resource.use_state_unavailable")?;
        operation()
    }

    fn current_identity_epoch(&self) -> u64 {
        self.identity_epoch.load(Ordering::Acquire)
    }

    fn begin_prepare(
        &self,
        person_id: &str,
        workspace_id: &str,
        request: &ResourceUsePrepareRequest,
        now: u64,
    ) -> Result<BeginPrepare, &'static str> {
        let target_key = resource_use_target_key(&request.target);
        let idempotency_key = (
            person_id.to_owned(),
            workspace_id.to_owned(),
            request.idempotency_key.clone(),
        );
        let active_key = (
            person_id.to_owned(),
            workspace_id.to_owned(),
            target_key.clone(),
        );
        let mut state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        state.prune_for_reservation(now);
        if let Some(use_id) = state.idempotency.get(&idempotency_key) {
            let operation = state
                .operations
                .get(use_id)
                .ok_or("resource.use_state_unavailable")?;
            if operation.target_key != target_key {
                return Err("resource.use_idempotency_conflict");
            }
            if operation.preparing {
                return Err("resource.use_prepare_in_progress");
            }
            return Ok(BeginPrepare::Existing(operation.snapshot.clone()));
        }
        if state.active_targets.contains_key(&active_key) {
            return Err("resource.use_target_busy");
        }
        let use_id = format!("resource-use-{}", random_hex(16)?);
        let snapshot = ResourceUseSnapshot {
            contract_version: RESOURCE_USE_CONTRACT_VERSION,
            use_id: use_id.clone(),
            target: request.target.clone(),
            pipeline_id: "resource.pending/v1".to_owned(),
            route: ResourceUseRoute::Unsupported,
            capabilities: Vec::new(),
            phase: ResourceUsePhase::Prepared,
            component_id: None,
            tool_id: None,
            instance_id: None,
            created_instance: false,
            browser_instance_id: None,
            component_command_id: None,
            module_id: None,
            module_open_ticket: None,
            module_open_result: None,
            error_code: None,
            created_at_unix_ms: now,
            updated_at_unix_ms: now,
        };
        state.idempotency.insert(idempotency_key, use_id.clone());
        state.active_targets.insert(active_key, use_id.clone());
        state.operations.insert(
            use_id.clone(),
            ResourceUseOperation {
                person_id: person_id.to_owned(),
                workspace_id: workspace_id.to_owned(),
                target_key,
                identity_epoch: self.identity_epoch.load(Ordering::Acquire),
                preparing: true,
                prepare_expired: false,
                cancelling: false,
                module_references_released: false,
                module_media_opening: false,
                module_media_lease: None,
                snapshot,
                plan: None,
                prepare_expires_at_unix_ms: now.saturating_add(RESOURCE_USE_PREPARE_LEASE_MS),
                cleanup_retry_at_unix_ms: now.saturating_add(RESOURCE_USE_PREPARE_LEASE_MS),
            },
        );
        drop(state);
        self.notify_reaper();
        Ok(BeginPrepare::Reserved(use_id))
    }

    fn finish_prepare(
        &self,
        use_id: &str,
        mut snapshot: ResourceUseSnapshot,
        plan: ResourceUseExecutionPlan,
        now: u64,
    ) -> Result<ResourceUseSnapshot, &'static str> {
        let mut state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let operation = state
            .operations
            .get_mut(use_id)
            .ok_or("resource.use_not_found")?;
        if operation.prepare_expired || now >= operation.prepare_expires_at_unix_ms {
            operation.preparing = false;
            operation.prepare_expired = true;
            operation.snapshot.phase = ResourceUsePhase::Cancelled;
            operation.snapshot.error_code = Some("resource.use_prepare_expired".to_owned());
            operation.snapshot.updated_at_unix_ms = now;
            operation.plan = Some(plan);
            return Err("resource.use_prepare_expired");
        }
        snapshot.updated_at_unix_ms = now;
        operation.preparing = false;
        operation.snapshot = snapshot.clone();
        operation.plan = Some(plan);
        if snapshot.phase.is_terminal() {
            let active_key = (
                operation.person_id.clone(),
                operation.workspace_id.clone(),
                operation.target_key.clone(),
            );
            state.release_active_target_if_owned(&active_key, use_id);
        }
        drop(state);
        self.notify_reaper();
        Ok(snapshot)
    }

    fn fail_prepare(&self, use_id: &str, code: &'static str, now: u64) {
        if let Ok(mut state) = self.shared.lock() {
            let active_key = state.operations.get_mut(use_id).map(|operation| {
                operation.preparing = false;
                operation.snapshot.phase = ResourceUsePhase::Failed;
                operation.snapshot.error_code = Some(code.to_owned());
                operation.snapshot.updated_at_unix_ms = now;
                (
                    operation.person_id.clone(),
                    operation.workspace_id.clone(),
                    operation.target_key.clone(),
                )
            });
            if let Some(active_key) = active_key {
                state.release_active_target_if_owned(&active_key, use_id);
            }
        }
    }

    fn operation_for_owner(
        &self,
        person_id: &str,
        workspace_id: &str,
        use_id: &str,
    ) -> Result<ResourceUseOperation, &'static str> {
        let state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let operation = state
            .operations
            .get(use_id)
            .ok_or("resource.use_not_found")?;
        if operation.person_id != person_id || operation.workspace_id != workspace_id {
            return Err("resource.use_owner_mismatch");
        }
        if operation.preparing {
            return Err("resource.use_prepare_in_progress");
        }
        Ok(operation.clone())
    }

    fn with_reserved_projection<T>(
        &self,
        person_id: &str,
        workspace_id: &str,
        use_id: &str,
        project: impl FnOnce(&str, &str) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let operation = state
            .operations
            .get(use_id)
            .ok_or("resource.use_not_found")?;
        if operation.person_id != person_id || operation.workspace_id != workspace_id {
            return Err("resource.use_owner_mismatch");
        }
        if operation.preparing || operation.snapshot.phase != ResourceUsePhase::Prepared {
            return Err("resource.use_not_projectable");
        }
        if unix_time_ms()? >= operation.prepare_expires_at_unix_ms {
            return Err("resource.use_prepare_expired");
        }
        if !operation.snapshot.created_instance {
            return Err("resource.use_projection_not_reserved");
        }
        let ResourceUseExecutionPlan::Component {
            component_id,
            instance_id,
            ..
        } = operation
            .plan
            .as_ref()
            .ok_or("resource.use_plan_unavailable")?
        else {
            return Err("resource.use_projection_unavailable");
        };
        project(component_id, instance_id)
    }

    pub(crate) fn snapshots_for_owner(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<Vec<ResourceUseSnapshot>, &'static str> {
        let state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let mut snapshots = state
            .operations
            .values()
            .filter(|operation| {
                operation.person_id == person_id && operation.workspace_id == workspace_id
            })
            .map(|operation| operation.snapshot.clone())
            .collect::<Vec<_>>();
        snapshots.sort_by(|left, right| {
            right
                .updated_at_unix_ms
                .cmp(&left.updated_at_unix_ms)
                .then_with(|| right.use_id.cmp(&left.use_id))
        });
        snapshots.truncate(RESOURCE_USE_AGENT_LIST_MAX_OPERATIONS);
        Ok(snapshots)
    }

    fn begin_commit(
        &self,
        person_id: &str,
        workspace_id: &str,
        use_id: &str,
        now: u64,
    ) -> Result<ResourceUseOperation, &'static str> {
        let mut state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let operation = state
            .operations
            .get_mut(use_id)
            .ok_or("resource.use_not_found")?;
        if operation.person_id != person_id || operation.workspace_id != workspace_id {
            return Err("resource.use_owner_mismatch");
        }
        if operation.preparing {
            return Err("resource.use_prepare_in_progress");
        }
        if operation.snapshot.phase == ResourceUsePhase::Prepared
            && now >= operation.prepare_expires_at_unix_ms
        {
            return Err("resource.use_prepare_expired");
        }
        match operation.snapshot.phase {
            ResourceUsePhase::Prepared => {
                if operation.plan.is_none() {
                    return Err("resource.use_plan_unavailable");
                }
                operation.snapshot.phase = ResourceUsePhase::Committing;
                operation.snapshot.updated_at_unix_ms = now;
                Ok(operation.clone())
            }
            ResourceUsePhase::Opening | ResourceUsePhase::Queued | ResourceUsePhase::Completed => {
                Ok(operation.clone())
            }
            ResourceUsePhase::Committing => Err("resource.use_commit_in_progress"),
            ResourceUsePhase::Failed | ResourceUsePhase::Cancelled => {
                Err("resource.use_not_committable")
            }
        }
    }

    fn finish_commit(
        &self,
        use_id: &str,
        phase: ResourceUsePhase,
        component_command_id: Option<String>,
        browser_instance_id: Option<String>,
        now: u64,
    ) -> Result<ResourceUseSnapshot, &'static str> {
        let mut state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let operation = state
            .operations
            .get_mut(use_id)
            .ok_or("resource.use_not_found")?;
        operation.snapshot.phase = phase;
        operation.snapshot.component_command_id = component_command_id;
        operation.snapshot.browser_instance_id = browser_instance_id;
        operation.snapshot.updated_at_unix_ms = now;
        if phase == ResourceUsePhase::Opening {
            operation.prepare_expires_at_unix_ms =
                now.saturating_add(RESOURCE_USE_PREPARE_LEASE_MS);
        }
        let snapshot = operation.snapshot.clone();
        // The active-target lock only serializes prepare -> dispatch. A queued
        // command is owned by the instance queue and must not block a later
        // user action for the same resource.
        if phase.is_terminal() || phase == ResourceUsePhase::Queued {
            let key = (
                operation.person_id.clone(),
                operation.workspace_id.clone(),
                operation.target_key.clone(),
            );
            state.release_active_target_if_owned(&key, use_id);
        }
        drop(state);
        self.notify_reaper();
        Ok(snapshot)
    }

    fn store_module_ticket(
        &self,
        use_id: &str,
        ticket: ResourceUseModuleOpenTicket,
    ) -> Result<(), &'static str> {
        let mut state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let operation = state
            .operations
            .get_mut(use_id)
            .ok_or("resource.use_not_found")?;
        if operation.snapshot.phase != ResourceUsePhase::Committing
            || operation.snapshot.route != ResourceUseRoute::Module
            || ticket.use_id != use_id
        {
            return Err("resource.use_not_committable");
        }
        operation.snapshot.module_open_ticket = Some(ticket);
        Ok(())
    }

    fn finish_module_open(
        &self,
        person_id: &str,
        workspace_id: &str,
        request: &ResourceUseModuleOpenResultRequest,
        now: u64,
        release_unowned_ticket: impl FnOnce(
            &ResourceUseModuleOpenTicket,
            Option<&media::ModuleMediaLease>,
        ) -> Result<(), &'static str>,
    ) -> Result<ResourceUseSnapshot, &'static str> {
        let mut state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let operation = state
            .operations
            .get_mut(&request.use_id)
            .ok_or("resource.use_not_found")?;
        if operation.person_id != person_id || operation.workspace_id != workspace_id {
            return Err("resource.use_owner_mismatch");
        }
        if operation.snapshot.route != ResourceUseRoute::Module
            || operation
                .snapshot
                .module_open_ticket
                .as_ref()
                .map(|ticket| ticket.ticket_id.as_str())
                != Some(request.ticket_id.as_str())
        {
            return Err("resource.use_module_ticket_mismatch");
        }
        if let Some(result) = &operation.snapshot.module_open_result {
            return if result == &request.result {
                Ok(operation.snapshot.clone())
            } else {
                Err("resource.use_module_result_conflict")
            };
        }
        if operation.cancelling || operation.snapshot.phase != ResourceUsePhase::Opening {
            return Err("resource.use_module_not_opening");
        }
        if now >= operation.prepare_expires_at_unix_ms {
            return Err("resource.use_prepare_expired");
        }
        if operation.snapshot.module_id.as_deref() == Some(MULTIMEDIA_MODULE_ID)
            && let ResourceUseModuleOpenResult::Opened {
                instance_id,
                session_id,
                capabilities,
                reference_ownership,
            } = &request.result
        {
            let lease = operation
                .module_media_lease
                .as_ref()
                .ok_or("resource.use_module_source_unconfirmed")?;
            if lease.instance_id != *instance_id
                || lease.result.source.source_id != *session_id
                || *reference_ownership != ResourceUseModuleReferenceOwnership::Transferred
                || capabilities != &["open".to_owned(), "play".to_owned()]
            {
                return Err("resource.use_module_source_mismatch");
            }
        }
        if matches!(
            &request.result,
            ResourceUseModuleOpenResult::Failed { .. }
                | ResourceUseModuleOpenResult::Opened {
                    reference_ownership: ResourceUseModuleReferenceOwnership::Unused,
                    ..
                }
        ) {
            release_unowned_ticket(
                operation
                    .snapshot
                    .module_open_ticket
                    .as_ref()
                    .ok_or("resource.use_module_ticket_mismatch")?,
                operation.module_media_lease.as_ref(),
            )?;
            operation.module_references_released = true;
        }
        match &request.result {
            ResourceUseModuleOpenResult::Opened { capabilities, .. } => {
                operation.snapshot.phase = ResourceUsePhase::Completed;
                operation.snapshot.capabilities = capabilities.clone();
            }
            ResourceUseModuleOpenResult::Failed { error_code } => {
                operation.snapshot.phase = ResourceUsePhase::Failed;
                operation.snapshot.error_code = Some(error_code.clone());
            }
        }
        operation.snapshot.module_open_result = Some(request.result.clone());
        operation.snapshot.updated_at_unix_ms = now;
        let key = (
            operation.person_id.clone(),
            operation.workspace_id.clone(),
            operation.target_key.clone(),
        );
        let snapshot = operation.snapshot.clone();
        // The module owns successful sessions; this ledger owns only unopened tickets.
        operation.plan = None;
        state.release_active_target_if_owned(&key, &request.use_id);
        Ok(snapshot)
    }

    fn release_module_references(
        &self,
        person_id: &str,
        workspace_id: &str,
        request: &ResourceUseModuleReferenceReleaseRequest,
        release: impl FnOnce(&ResourceUseModuleOpenTicket) -> Result<(), &'static str>,
    ) -> Result<ResourceUseModuleReferenceReleaseResult, &'static str> {
        let mut state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let operation = state
            .operations
            .get_mut(&request.use_id)
            .ok_or("resource.use_not_found")?;
        if operation.person_id != person_id || operation.workspace_id != workspace_id {
            return Err("resource.use_owner_mismatch");
        }
        let ticket = operation
            .snapshot
            .module_open_ticket
            .as_ref()
            .filter(|ticket| ticket.ticket_id == request.ticket_id)
            .ok_or("resource.use_module_ticket_mismatch")?;
        if let Some(ResourceUseModuleOpenResult::Opened { session_id, .. }) =
            &operation.snapshot.module_open_result
        {
            if request.session_id.as_deref() != Some(session_id.as_str()) {
                return Err("resource.use_module_session_mismatch");
            }
        } else if operation.snapshot.phase == ResourceUsePhase::Opening {
            // The ticket is still route-owned; a reuse/close may discard it before acknowledgement.
        } else if request.session_id.is_some() {
            return Err("resource.use_module_session_mismatch");
        } else if !matches!(
            operation.snapshot.phase,
            ResourceUsePhase::Failed | ResourceUsePhase::Cancelled
        ) {
            return Err("resource.use_module_not_opening");
        }
        if operation.module_references_released {
            return Ok(ResourceUseModuleReferenceReleaseResult { released: false });
        }
        release(ticket)?;
        operation.module_references_released = true;
        Ok(ResourceUseModuleReferenceReleaseResult { released: true })
    }

    fn finish_failed_commit_cleanup(
        &self,
        use_id: &str,
        dispatch_code: &'static str,
        cleanup_result: Result<(), &'static str>,
        now: u64,
    ) {
        if let Ok(mut state) = self.shared.lock() {
            let Some(operation) = state.operations.get_mut(use_id) else {
                return;
            };
            operation.snapshot.error_code = Some(dispatch_code.to_owned());
            operation.snapshot.updated_at_unix_ms = now;
            operation.cancelling = false;
            let key = (
                operation.person_id.clone(),
                operation.workspace_id.clone(),
                operation.target_key.clone(),
            );
            if cleanup_result.is_ok() {
                operation.snapshot.phase = ResourceUsePhase::Failed;
                operation.plan = None;
                state.release_active_target_if_owned(&key, use_id);
            } else {
                operation.snapshot.phase = ResourceUsePhase::Cancelled;
                operation.cleanup_retry_at_unix_ms =
                    now.saturating_add(RESOURCE_USE_CLEANUP_RETRY_MS);
                drop(state);
                self.notify_reaper();
            }
        }
    }

    fn cancel_with_cleanup(
        &self,
        person_id: &str,
        workspace_id: &str,
        use_id: &str,
        now: u64,
        cleanup: impl FnOnce(&ResourceUseOperation) -> Result<(), &'static str>,
    ) -> Result<ResourceUseCancelResult, &'static str> {
        let operation = {
            let mut state = self
                .shared
                .lock()
                .map_err(|_| "resource.use_state_unavailable")?;
            let operation = state
                .operations
                .get_mut(use_id)
                .ok_or("resource.use_not_found")?;
            if operation.person_id != person_id || operation.workspace_id != workspace_id {
                return Err("resource.use_owner_mismatch");
            }
            if operation.preparing {
                return Err("resource.use_prepare_in_progress");
            }
            if operation.snapshot.phase == ResourceUsePhase::Committing {
                return Err("resource.use_commit_in_progress");
            }
            if operation.snapshot.phase == ResourceUsePhase::Queued {
                return Err("resource.use_already_committed");
            }
            if operation.cancelling {
                return Err("resource.use_cancel_in_progress");
            }
            let cleanup_pending =
                operation.snapshot.phase == ResourceUsePhase::Cancelled && operation.plan.is_some();
            if operation.snapshot.phase.is_terminal() && !cleanup_pending {
                return Ok(ResourceUseCancelResult {
                    cancelled: false,
                    snapshot: operation.snapshot.clone(),
                });
            }
            operation.snapshot.phase = ResourceUsePhase::Cancelled;
            operation.snapshot.updated_at_unix_ms = now;
            operation.cancelling = true;
            operation.clone()
        };
        // Cancellation owns the plan before cleanup, and retains the target
        // reservation until cleanup succeeds so a new use cannot reuse its instance.
        let cleanup_result = cleanup(&operation);
        let mut state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let current = state
            .operations
            .get_mut(use_id)
            .ok_or("resource.use_not_found")?;
        current.snapshot.error_code = cleanup_result.as_ref().err().map(|code| (*code).to_owned());
        current.cancelling = false;
        if let Err(code) = cleanup_result {
            current.cleanup_retry_at_unix_ms = now.saturating_add(RESOURCE_USE_CLEANUP_RETRY_MS);
            drop(state);
            self.notify_reaper();
            return Err(code);
        }
        current.plan = None;
        let snapshot = current.snapshot.clone();
        let key = (
            operation.person_id,
            operation.workspace_id,
            operation.target_key,
        );
        state.release_active_target_if_owned(&key, use_id);
        Ok(ResourceUseCancelResult {
            cancelled: true,
            snapshot,
        })
    }

    fn claim_expired(&self, now: u64) -> Result<Vec<ResourceUseOperation>, &'static str> {
        let mut state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let mut claimed = Vec::new();
        let mut expired_preparing = Vec::new();
        for operation in state.operations.values_mut() {
            if operation.preparing {
                if now < operation.prepare_expires_at_unix_ms {
                    continue;
                }
                if !operation.prepare_expired {
                    operation.prepare_expired = true;
                    operation.snapshot.phase = ResourceUsePhase::Cancelled;
                    operation.snapshot.error_code = Some("resource.use_prepare_expired".to_owned());
                    operation.snapshot.updated_at_unix_ms = now;
                    expired_preparing.push((
                        operation.snapshot.use_id.clone(),
                        (
                            operation.person_id.clone(),
                            operation.workspace_id.clone(),
                            operation.target_key.clone(),
                        ),
                    ));
                }
                continue;
            }
            let cleanup_pending = operation.plan.is_some()
                && matches!(
                    operation.snapshot.phase,
                    ResourceUsePhase::Prepared
                        | ResourceUsePhase::Opening
                        | ResourceUsePhase::Cancelled
                );
            if !cleanup_pending || operation.cancelling {
                continue;
            }
            let prepared_expired = matches!(
                operation.snapshot.phase,
                ResourceUsePhase::Prepared | ResourceUsePhase::Opening
            ) && now >= operation.prepare_expires_at_unix_ms;
            let cancelled_retry = operation.snapshot.phase == ResourceUsePhase::Cancelled
                && now >= operation.cleanup_retry_at_unix_ms;
            if !prepared_expired && !cancelled_retry {
                continue;
            }
            operation.snapshot.phase = ResourceUsePhase::Cancelled;
            if prepared_expired {
                operation.prepare_expired = true;
                operation.snapshot.error_code = Some("resource.use_prepare_expired".to_owned());
            }
            operation.snapshot.updated_at_unix_ms = now;
            operation.cancelling = true;
            claimed.push(operation.clone());
        }
        for (use_id, key) in &expired_preparing {
            state.release_active_target_if_owned(key, use_id);
        }
        if !expired_preparing.is_empty() {
            let expired_ids = expired_preparing
                .into_iter()
                .map(|(use_id, _)| use_id)
                .collect::<HashSet<_>>();
            state
                .idempotency
                .retain(|_, use_id| !expired_ids.contains(use_id));
        }
        Ok(claimed)
    }

    fn finish_expired_cleanup(
        &self,
        operation: &ResourceUseOperation,
        cleanup_result: Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let mut state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let Some(current) = state.operations.get_mut(&operation.snapshot.use_id) else {
            return Ok(());
        };
        current.cancelling = false;
        if let Err(code) = cleanup_result {
            current.snapshot.error_code = Some(code.to_owned());
            current.cleanup_retry_at_unix_ms = current
                .snapshot
                .updated_at_unix_ms
                .max(unix_time_ms().unwrap_or_default())
                .saturating_add(RESOURCE_USE_CLEANUP_RETRY_MS);
            drop(state);
            self.notify_reaper();
            return Err(code);
        }
        current.plan = None;
        if current.prepare_expired {
            current.snapshot.error_code = Some("resource.use_prepare_expired".to_owned());
        }
        let key = (
            operation.person_id.clone(),
            operation.workspace_id.clone(),
            operation.target_key.clone(),
        );
        state.release_active_target_if_owned(&key, &operation.snapshot.use_id);
        Ok(())
    }

    fn notify_reaper(&self) {
        let (generation, wake) = &*self.reaper_signal;
        if let Ok(mut generation) = generation.lock() {
            *generation = generation.wrapping_add(1);
            wake.notify_one();
        }
    }

    fn wait_for_reaper_deadline(&self) -> Result<(), &'static str> {
        let (generation, wake) = &*self.reaper_signal;
        let mut observed = generation
            .lock()
            .map_err(|_| "resource.use_reaper_unavailable")?;
        loop {
            let next_deadline = {
                let state = self
                    .shared
                    .lock()
                    .map_err(|_| "resource.use_state_unavailable")?;
                state
                    .operations
                    .values()
                    .filter_map(|operation| {
                        if operation.cancelling {
                            return None;
                        }
                        if operation.preparing {
                            return (!operation.prepare_expired)
                                .then_some(operation.prepare_expires_at_unix_ms);
                        }
                        operation.plan.as_ref()?;
                        match operation.snapshot.phase {
                            ResourceUsePhase::Prepared | ResourceUsePhase::Opening => {
                                Some(operation.prepare_expires_at_unix_ms)
                            }
                            ResourceUsePhase::Cancelled => Some(operation.cleanup_retry_at_unix_ms),
                            _ => None,
                        }
                    })
                    .min()
            };
            let Some(deadline) = next_deadline else {
                observed = wake
                    .wait(observed)
                    .map_err(|_| "resource.use_reaper_unavailable")?;
                continue;
            };
            let now = unix_time_ms()?;
            if now >= deadline {
                return Ok(());
            }
            let wait = std::time::Duration::from_millis(deadline.saturating_sub(now));
            let (next, timeout) = wake
                .wait_timeout(observed, wait)
                .map_err(|_| "resource.use_reaper_unavailable")?;
            observed = next;
            if timeout.timed_out() {
                return Ok(());
            }
        }
    }

    fn drain_person(&self, person_id: &str) -> Result<Vec<ResourceUseOperation>, &'static str> {
        let mut state = self
            .shared
            .lock()
            .map_err(|_| "resource.use_state_unavailable")?;
        let use_ids = state
            .operations
            .iter()
            .filter(|(_, operation)| operation.person_id == person_id)
            .map(|(use_id, _)| use_id.clone())
            .collect::<Vec<_>>();
        let mut cleanup = Vec::new();
        for use_id in &use_ids {
            if let Some(operation) = state.operations.get_mut(use_id)
                && operation.plan.is_some()
                && !operation.preparing
                && matches!(
                    operation.snapshot.phase,
                    ResourceUsePhase::Prepared
                        | ResourceUsePhase::Opening
                        | ResourceUsePhase::Cancelled
                        | ResourceUsePhase::Failed
                )
            {
                operation.snapshot.phase = ResourceUsePhase::Cancelled;
                if !operation.cancelling {
                    operation.cancelling = true;
                    cleanup.push(operation.clone());
                }
            } else {
                state.operations.remove(use_id);
            }
        }
        let removed = use_ids.into_iter().collect::<HashSet<_>>();
        state
            .idempotency
            .retain(|_, use_id| !removed.contains(use_id));
        state
            .active_targets
            .retain(|_, use_id| !removed.contains(use_id));
        Ok(cleanup)
    }

    pub(crate) fn reap_expired(&self, app: &AppHandle) -> Result<usize, &'static str> {
        let now = unix_time_ms()?;
        let claimed = self.claim_expired(now)?;
        let mut cleaned = 0;
        let mut first_error = None;
        for operation in claimed {
            let cleanup_result = resource_use_cleanup_trace().and_then(|trace| {
                self.with_cleanup_transition(|| {
                    cleanup_operation(
                        app,
                        app.state::<DesktopModeState>().inner(),
                        app.state::<DesktopResourceManagerState>().inner(),
                        app.state::<DesktopComponentState>().inner(),
                        app.state::<DesktopFilePickerState>().inner(),
                        app.state::<DesktopMediaSourceState>().inner(),
                        &operation,
                        &trace,
                    )
                })
            });
            if self
                .finish_expired_cleanup(&operation, cleanup_result)
                .is_ok()
            {
                cleaned += 1;
            } else {
                first_error.get_or_insert("resource.use_cleanup_failed");
            }
        }
        first_error.map_or(Ok(cleaned), Err)
    }

    pub(crate) fn clear_person_and_components(
        &self,
        app: &AppHandle,
        person_id: &str,
    ) -> Result<(), &'static str> {
        let _transition = self
            .identity_transition
            .write()
            .map_err(|_| "resource.use_state_unavailable")?;
        self.identity_epoch.fetch_add(1, Ordering::AcqRel);
        let operations = self.drain_person(person_id)?;
        let mut first_error = None;
        for operation in operations {
            let result = resource_use_cleanup_trace().and_then(|trace| {
                cleanup_operation(
                    app,
                    app.state::<DesktopModeState>().inner(),
                    app.state::<DesktopResourceManagerState>().inner(),
                    app.state::<DesktopComponentState>().inner(),
                    app.state::<DesktopFilePickerState>().inner(),
                    app.state::<DesktopMediaSourceState>().inner(),
                    &operation,
                    &trace,
                )
            });
            if let Err(code) = self.finish_expired_cleanup(&operation, result) {
                first_error.get_or_insert(code);
            }
        }
        if let Err(code) = app.state::<DesktopComponentState>().clear_person(person_id) {
            first_error.get_or_insert(code);
        }
        first_error.map_or(Ok(()), Err)
    }
}

fn resource_use_cleanup_trace() -> Result<yichen_contracts::TraceContext, &'static str> {
    #[cfg(test)]
    precise_fault_tests::before_cleanup_trace()?;
    yichen_contracts::TraceContext::root(random_hex(16)?, random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

pub(crate) fn run_expired_resource_use_reaper(app: AppHandle) {
    loop {
        let state = app.state::<DesktopResourceUseState>();
        if state.wait_for_reaper_deadline().is_err() {
            return;
        }
        let _ = state.reap_expired(&app);
    }
}

async fn wait_for_use_control_revision(
    mut read_revision: impl FnMut() -> Result<u64, &'static str>,
) -> Result<u64, &'static str> {
    for attempt in 0..20 {
        match read_revision() {
            Ok(revision) if revision > 0 => return Ok(revision),
            Ok(_) | Err("component.instance_command_control_revision_unavailable") => {}
            Err(code) => return Err(code),
        }
        if attempt < 19 {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }
    Err("component.instance_command_control_revision_timeout")
}

fn resource_use_target_key(target: &ResourceUseTarget) -> String {
    match target {
        ResourceUseTarget::Local {
            resource_id,
            item_id,
        } => format!("local:{resource_id}:{}", item_id.as_deref().unwrap_or("")),
        ResourceUseTarget::External {
            module_id,
            module_resource_id,
        } => format!("external:{module_id}:{module_resource_id}"),
    }
}

fn validate_request<T>(request: &CommandEnvelope<T>, command: &str) -> Result<(), &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != command {
        return Err("ipc.unknown_command");
    }
    Ok(())
}

fn failed_response<T, R>(
    request: CommandEnvelope<T>,
    code: &'static str,
) -> Result<CommandResponseEnvelope<R>, &'static str> {
    failed_response_with_capacity(request, code, None)
}

fn failed_response_with_capacity<T, R>(
    request: CommandEnvelope<T>,
    code: &'static str,
    max_instances: Option<usize>,
) -> Result<CommandResponseEnvelope<R>, &'static str> {
    failed_response_with_details(request, code, None, max_instances)
}

fn failed_response_with_details<T, R>(
    request: CommandEnvelope<T>,
    code: &'static str,
    cause_code: Option<&'static str>,
    max_instances: Option<usize>,
) -> Result<CommandResponseEnvelope<R>, &'static str> {
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let (category, retryability, severity) = match code {
        "component.instance_create_capacity_reached" => (
            ErrorCategory::RateLimited,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        "resource.use_prepare_expired" | "resource.use_source_changed" => (
            ErrorCategory::Conflict,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        _ => (
            ErrorCategory::Internal,
            Retryability::Manual,
            ErrorSeverity::Error,
        ),
    };
    let mut error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        severity,
        trace.trace_id.clone(),
    )
    .map_err(|_| "desktop.error_envelope_unavailable")?;
    if let Some(cause_code) = cause_code {
        error.cause_code = Some(cause_code.to_owned());
        error.safe_params.insert(
            "cause_code".to_owned(),
            SafeValue::String(cause_code.to_owned()),
        );
    }
    if let Some(max_instances) = max_instances {
        error.safe_params.insert(
            "max_instances".to_owned(),
            SafeValue::Integer(
                i64::try_from(max_instances).map_err(|_| "desktop.error_envelope_unavailable")?,
            ),
        );
    }
    error
        .validate()
        .map_err(|_| "desktop.error_envelope_unavailable")?;
    CommandResponseEnvelope::failed(trace, request.command_id, error)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[allow(clippy::too_many_arguments)]
async fn prepare_use(
    app: &AppHandle,
    identity: &DesktopIdentityState,
    state: &DesktopResourceUseState,
    manager: &DesktopResourceManagerState,
    components: &DesktopComponentState,
    media_sources: &DesktopMediaSourceState,
    person_id: &str,
    workspace_id: &str,
    request: &ResourceUsePrepareRequest,
    use_id: &str,
    trace: &yichen_contracts::TraceContext,
) -> Result<(ResourceUseSnapshot, ResourceUseExecutionPlan), ResourceUsePrepareFailure> {
    match &request.target {
        ResourceUseTarget::Local {
            resource_id,
            item_id,
        } => {
            let source = resolve_local_resource_use_source(
                app,
                manager,
                person_id,
                *resource_id,
                item_id.as_deref(),
            )
            .await?;
            let Some(route) = state.registry.resolve_local(&source.target_path) else {
                return Ok((
                    terminal_unsupported_snapshot(use_id, request.target.clone())?,
                    ResourceUseExecutionPlan::Unsupported,
                ));
            };
            let display_name = source
                .target_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "本地资源".to_owned());
            let source_fence = local_source_fence(&source.target_path)?;
            let LocalPipeline::Module(route) = route;
            if route.module_id == MULTIMEDIA_MODULE_ID {
                let siblings = crate::resource_manager::resolve_local_resource_use_siblings(
                    app,
                    manager,
                    person_id,
                    *resource_id,
                    &source.target_path,
                )
                .await?;
                let queue =
                    media::local_queue(&state.registry, *resource_id, &request.target, siblings)?;
                let kind = if route.mime_type.starts_with("audio/") {
                    MediaSourceKind::Audio
                } else {
                    MediaSourceKind::Video
                };
                let plan = media::MediaUsePlan {
                    kind,
                    display_name: display_name.clone(),
                    mime_type: route.mime_type.clone(),
                    source: media::MediaUseSource::Local(ResourceUseLocalModuleSource {
                        package_root: source.package_root,
                        target_path: source.target_path,
                        display_name: display_name.clone(),
                        mime_type: route.mime_type.clone(),
                        source_fence,
                    }),
                    queue,
                    lyrics_lrc: None,
                    lyrics_tlrc: None,
                    danmaku_cid: None,
                };
                return media::prepare(use_id, request, route, plan);
            }
            // The resolver has already canonicalized and authorized this source.
            // Only the opaque identity, never the path, crosses the module port.
            let source_id = format!(
                "notebook-source-{:x}",
                Sha256::digest(source.target_path.as_os_str().as_encoded_bytes())
            );
            let now = unix_time_ms()?;
            let snapshot = ResourceUseSnapshot {
                contract_version: RESOURCE_USE_CONTRACT_VERSION,
                use_id: use_id.to_owned(),
                target: request.target.clone(),
                pipeline_id: route.pipeline_id,
                route: ResourceUseRoute::Module,
                capabilities: route.capabilities,
                phase: ResourceUsePhase::Prepared,
                component_id: None,
                tool_id: None,
                instance_id: None,
                created_instance: false,
                browser_instance_id: None,
                component_command_id: None,
                module_id: Some(route.module_id.clone()),
                module_open_ticket: None,
                module_open_result: None,
                error_code: None,
                created_at_unix_ms: now,
                updated_at_unix_ms: now,
            };
            Ok((
                snapshot,
                ResourceUseExecutionPlan::Module {
                    module_id: route.module_id,
                    source_id,
                    instance_policy: request.instance_policy,
                    requested_instance_id: request.requested_instance_id.clone(),
                    source: Box::new(ResourceUseLocalModuleSource {
                        package_root: source.package_root,
                        target_path: source.target_path,
                        display_name,
                        mime_type: route.mime_type,
                        source_fence,
                    }),
                },
            ))
        }
        ResourceUseTarget::External {
            module_id,
            module_resource_id,
        } => {
            let entry = resolve_external_resource_use_source(
                app,
                person_id,
                module_id,
                *module_resource_id,
            )
            .await?;
            let preparation = app
                .state::<ExternalPlatformServices>()
                .prepare_launch(person_id, &entry)
                .await
                .map_err(ResourceUsePrepareFailure::from_external)?;
            match preparation {
                ExternalIndexV2LaunchPreparation::WebReady { url, .. } => {
                    if !(url.starts_with("https://") || url.starts_with("http://")) {
                        return Err("resource.use_external_url_invalid".into());
                    }
                    let descriptor = state
                        .registry
                        .external_web()
                        .ok_or("resource.use_pipeline_registry_unavailable")?;
                    let now = unix_time_ms()?;
                    Ok((
                        ResourceUseSnapshot {
                            contract_version: RESOURCE_USE_CONTRACT_VERSION,
                            use_id: use_id.to_owned(),
                            target: request.target.clone(),
                            pipeline_id: descriptor.pipeline_id.clone(),
                            route: ResourceUseRoute::Browser,
                            capabilities: descriptor.capabilities.clone(),
                            phase: ResourceUsePhase::Prepared,
                            component_id: None,
                            tool_id: None,
                            instance_id: None,
                            created_instance: false,
                            browser_instance_id: None,
                            component_command_id: None,
                            module_id: None,
                            module_open_ticket: None,
                            module_open_result: None,
                            error_code: None,
                            created_at_unix_ms: now,
                            updated_at_unix_ms: now,
                        },
                        ResourceUseExecutionPlan::Browser { url },
                    ))
                }
                ExternalIndexV2LaunchPreparation::AudioReady {
                    stream_url,
                    mime_type,
                    lyrics_lrc,
                    lyrics_tlrc,
                    entry,
                } => prepare_external_component(
                    state,
                    identity,
                    components,
                    media_sources,
                    person_id,
                    workspace_id,
                    request,
                    use_id,
                    trace,
                    &entry,
                    state
                        .registry
                        .external_audio()
                        .ok_or("resource.use_pipeline_registry_unavailable")?,
                    MediaSourceKind::Audio,
                    stream_url,
                    Some(mime_type),
                    lyrics_lrc,
                    lyrics_tlrc,
                    None,
                ),
                ExternalIndexV2LaunchPreparation::VideoReady {
                    play_url,
                    danmaku_cid,
                    entry,
                } => prepare_external_component(
                    state,
                    identity,
                    components,
                    media_sources,
                    person_id,
                    workspace_id,
                    request,
                    use_id,
                    trace,
                    &entry,
                    state
                        .registry
                        .external_video()
                        .ok_or("resource.use_pipeline_registry_unavailable")?,
                    MediaSourceKind::Video,
                    play_url,
                    None,
                    None,
                    None,
                    danmaku_cid,
                ),
                ExternalIndexV2LaunchPreparation::Unavailable { .. } => Ok((
                    terminal_unsupported_snapshot(use_id, request.target.clone())?,
                    ResourceUseExecutionPlan::Unsupported,
                )),
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_external_component(
    _state: &DesktopResourceUseState,
    _identity: &DesktopIdentityState,
    _components: &DesktopComponentState,
    _media_sources: &DesktopMediaSourceState,
    _person_id: &str,
    _workspace_id: &str,
    request: &ResourceUsePrepareRequest,
    use_id: &str,
    _trace: &yichen_contracts::TraceContext,
    entry: &yichen_contracts::ExternalIndexV2Entry,
    route: ModulePipeline,
    kind: MediaSourceKind,
    upstream_url: String,
    prepared_mime_type: Option<String>,
    lyrics_lrc: Option<String>,
    lyrics_tlrc: Option<String>,
    danmaku_cid: Option<u64>,
) -> Result<(ResourceUseSnapshot, ResourceUseExecutionPlan), ResourceUsePrepareFailure> {
    let provider_id = entry.remote_provider.clone().unwrap_or_else(|| {
        if entry.module_id == "bilibili" {
            "bilibili".to_owned()
        } else {
            "unknown".to_owned()
        }
    });
    let mime_type = prepared_mime_type.unwrap_or_else(|| route.mime_type.clone());
    let request_headers = stream_request_headers(entry);
    media::prepare(
        use_id,
        request,
        route,
        media::MediaUsePlan {
            kind,
            display_name: entry.mechanical_name.clone(),
            mime_type,
            source: media::MediaUseSource::Network {
                provider_id,
                upstream_url,
                request_headers,
            },
            queue: vec![yichen_contracts::ResourceUseMediaQueueEntry {
                target: request.target.clone(),
                title: entry.mechanical_name.clone(),
            }],
            lyrics_lrc: bounded_network_lyric(lyrics_lrc),
            lyrics_tlrc: bounded_network_lyric(lyrics_tlrc),
            danmaku_cid,
        },
    )
}

fn bounded_network_lyric(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty() && text.len() <= NETWORK_LYRIC_COMMAND_MAX_BYTES)
}

#[allow(clippy::too_many_arguments)]
fn materialize_module_ticket(
    manager: &DesktopResourceManagerState,
    person_id: &str,
    module_id: &str,
    source_id: &str,
    use_id: &str,
    instance_policy: ResourceUseInstancePolicy,
    requested_instance_id: &Option<String>,
    source: &ResourceUseLocalModuleSource,
) -> Result<ResourceUseModuleOpenTicket, &'static str> {
    if local_source_fence(&source.target_path)? != source.source_fence {
        return Err("resource.use_source_changed");
    }
    let ticket_id = format!("notebook-open-{}", random_hex(16)?);
    let registry = manager.file_registry();
    let now = unix_time_ms()?;
    let expires_at = now.saturating_add(REFERENCE_LEASE_MS);
    let scope = FileAccessScope::new(person_id.to_owned(), None)
        .map_err(|_| "resource.use_scope_invalid")?;
    let relative_path = source
        .target_path
        .strip_prefix(&source.package_root)
        .map_err(|_| "resource.use_target_unavailable")?;
    let container = registry
        .register_user_selection(scope.clone(), &source.package_root, now, expires_at)
        .map_err(|_| "resource.use_container_reference_failed")?;
    let read_reference = match registry.issue_readonly_descendant(
        &container.reference_id,
        &scope,
        relative_path,
        FileReferenceLifetime::Session {
            expires_at_unix_ms: expires_at,
        },
        now,
    ) {
        Ok(reference) => reference,
        Err(_) => {
            let _ = registry.revoke_reference(&container.reference_id);
            return Err("resource.use_read_reference_failed");
        }
    };
    // This grants a bounded candidate Write reference, not edit capability.
    // Source sessions and the actual format engine independently fail closed.
    // Keep its authority separate from the read-only resource container.
    let write_reference = if module_id == NOTEBOOK_MODULE_ID
        && source
            .target_path
            .metadata()
            .is_ok_and(|metadata| !metadata.permissions().readonly())
    {
        registry
            .register_user_save_target(scope.clone(), &source.target_path, now, expires_at)
            .ok()
    } else {
        None
    };
    let _ = registry.revoke_reference(&container.reference_id);
    let ticket = ResourceUseModuleOpenTicket {
        use_id: use_id.to_owned(),
        ticket_id,
        module_id: module_id.to_owned(),
        source_id: source_id.to_owned(),
        instance_policy,
        requested_instance_id: requested_instance_id.clone(),
        source: ResourceUseModuleSource::OriginalFile {
            read_reference_id: read_reference.reference_id,
            write_reference_id: write_reference.map(|reference| reference.reference_id),
            display_name: source.display_name.clone(),
            mime_type: source.mime_type.clone(),
            size_bytes: source.source_fence.size_bytes,
            original_extension: relative_path
                .extension()
                .and_then(|value| value.to_str())
                .map(str::to_ascii_lowercase),
        },
    };
    match local_source_fence(&source.target_path) {
        Ok(fence) if fence == source.source_fence => Ok(ticket),
        _ => {
            revoke_module_ticket(manager, &ticket)?;
            Err("resource.use_source_changed")
        }
    }
}

fn revoke_module_ticket(
    manager: &DesktopResourceManagerState,
    ticket: &ResourceUseModuleOpenTicket,
) -> Result<(), &'static str> {
    let ResourceUseModuleSource::OriginalFile {
        read_reference_id,
        write_reference_id,
        ..
    } = &ticket.source
    else {
        return Ok(());
    };
    let registry = manager.file_registry();
    let mut failed = false;
    for reference_id in std::iter::once(read_reference_id).chain(write_reference_id.as_ref()) {
        if let Err(error) = registry.revoke_reference(reference_id)
            && error.kind() != yichen_files::FileErrorKind::ReferenceNotFound
        {
            failed = true;
        }
    }
    if failed {
        Err("resource.use_reference_cleanup_failed")
    } else {
        Ok(())
    }
}

fn materialize_component_command(
    _manager: &DesktopResourceManagerState,
    _person_id: &str,
    plan: &ResourceUseComponentCommand,
) -> Result<MaterializedComponentCommand, &'static str> {
    let ResourceUseComponentCommand::Ready(command) = plan;
    Ok(MaterializedComponentCommand {
        command: command.clone(),
        read_reference_id: None,
        write_reference_id: None,
        reference_expires_at_unix_ms: None,
    })
}

struct ResolveComponentInstanceInput<'a> {
    components: &'a DesktopComponentState,
    person_id: &'a str,
    workspace_id: &'a str,
    component_id: &'a str,
    policy: ResourceUseInstancePolicy,
    requested_instance_id: Option<&'a str>,
    reservation_owner: &'a str,
    trace: &'a yichen_contracts::TraceContext,
}

fn resolve_component_instance(
    input: ResolveComponentInstanceInput<'_>,
) -> Result<(String, bool), ResourceUsePrepareFailure> {
    let ResolveComponentInstanceInput {
        components,
        person_id,
        workspace_id,
        component_id,
        policy,
        requested_instance_id,
        reservation_owner,
        trace,
    } = input;
    let list = CommandEnvelope::new(
        trace
            .child(random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?,
        format!("resource-use-list-{}", random_hex(8)?),
        COMPONENT_INSTANCE_LIST_COMMAND,
        ComponentInstanceListRequest {},
    )
    .map_err(|_| "component.instance_list_invalid")?;
    let listed = components
        .handle_instance_list(list, Some((person_id.to_owned(), workspace_id.to_owned())))?;
    let instances = match listed.outcome {
        CommandOutcome::Succeeded { data } => data.instances,
        _ => return Err("component.instance_list_failed".into()),
    };
    let existing = match policy {
        ResourceUseInstancePolicy::Existing => instances
            .iter()
            .find(|instance| {
                Some(instance.instance_id.as_str()) == requested_instance_id
                    && instance.component_id == component_id
                    && instance.state != yichen_contracts::ComponentInstanceState::Destroyed
            })
            .map(|instance| instance.instance_id.clone())
            .ok_or("resource.use_instance_unavailable")
            .map(Some)?,
        ResourceUseInstancePolicy::ReuseOrCreate => instances
            .iter()
            .find(|instance| {
                instance.component_id == component_id
                    && instance.state == yichen_contracts::ComponentInstanceState::Active
            })
            .or_else(|| {
                instances.iter().find(|instance| {
                    instance.component_id == component_id
                        && instance.state == yichen_contracts::ComponentInstanceState::Suspended
                })
            })
            .map(|instance| instance.instance_id.clone()),
        ResourceUseInstancePolicy::AlwaysCreate => None,
    };
    if let Some(instance_id) = existing {
        return Ok((instance_id, false));
    }
    let catalog = components
        .catalog_snapshot()
        .map_err(|_| "component.catalog_unavailable")?
        .catalog;
    let create = CommandEnvelope::new(
        trace
            .child(random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?,
        format!("resource-use-create-{}", random_hex(8)?),
        COMPONENT_INSTANCE_CREATE_COMMAND,
        ComponentInstanceCreateRequest {
            catalog,
            component_id: component_id.to_owned(),
        },
    )
    .map_err(|_| "component.instance_create_invalid")?;
    let created = match components.handle_transient_create(
        create,
        Some((person_id.to_owned(), workspace_id.to_owned())),
        reservation_owner,
    ) {
        Ok(created) => created,
        Err(failure) => {
            return Err(ResourceUsePrepareFailure {
                code: failure.code,
                cause_code: None,
                max_instances: failure.max_instances,
            });
        }
    };
    match created.outcome {
        CommandOutcome::Succeeded { data } => {
            let instance_id = data
                .instance
                .map(|instance| instance.instance_id)
                .ok_or("component.instance_create_failed")?;
            let created = data.status == yichen_contracts::ComponentInstanceCreateStatus::Created;
            Ok((instance_id, created))
        }
        _ => Err("component.instance_create_failed".into()),
    }
}

#[cfg(test)]
fn prepared_component_snapshot(
    use_id: &str,
    target: ResourceUseTarget,
    route: &ComponentPipeline,
    instance_id: String,
    created_instance: bool,
    now: u64,
) -> ResourceUseSnapshot {
    ResourceUseSnapshot {
        contract_version: RESOURCE_USE_CONTRACT_VERSION,
        use_id: use_id.to_owned(),
        target,
        pipeline_id: route.pipeline_id.clone(),
        route: ResourceUseRoute::Component,
        capabilities: route.capabilities.clone(),
        phase: ResourceUsePhase::Prepared,
        component_id: Some(route.component_id.clone()),
        tool_id: Some(route.tool_id.clone()),
        instance_id: Some(instance_id),
        created_instance,
        browser_instance_id: None,
        component_command_id: None,
        module_id: None,
        module_open_ticket: None,
        module_open_result: None,
        error_code: None,
        created_at_unix_ms: now,
        updated_at_unix_ms: now,
    }
}

fn terminal_unsupported_snapshot(
    use_id: &str,
    target: ResourceUseTarget,
) -> Result<ResourceUseSnapshot, &'static str> {
    let now = unix_time_ms()?;
    Ok(ResourceUseSnapshot {
        contract_version: RESOURCE_USE_CONTRACT_VERSION,
        use_id: use_id.to_owned(),
        target,
        pipeline_id: "resource.unsupported/v1".to_owned(),
        route: ResourceUseRoute::Unsupported,
        capabilities: Vec::new(),
        phase: ResourceUsePhase::Completed,
        component_id: None,
        tool_id: None,
        instance_id: None,
        created_instance: false,
        browser_instance_id: None,
        component_command_id: None,
        module_id: None,
        module_open_ticket: None,
        module_open_result: None,
        error_code: Some("resource.use_format_unsupported".to_owned()),
        created_at_unix_ms: now,
        updated_at_unix_ms: now,
    })
}

#[tauri::command]
pub fn resource_manager_use_component_projection(
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopResourceUseState>,
    components: State<'_, DesktopComponentState>,
    request: CommandEnvelope<ResourceUseComponentProjectionRequest>,
) -> Result<CommandResponseEnvelope<ComponentViewBinding>, &'static str> {
    validate_request(&request, RESOURCE_MANAGER_USE_COMPONENT_PROJECTION_COMMAND)?;
    let Some((person_id, workspace_id)) = identity.authenticated_component_context()? else {
        return Err("identity.authentication_required");
    };
    let projection_epoch = state
        .operation_for_owner(&person_id, &workspace_id, &request.payload.use_id)?
        .identity_epoch;
    let binding = state.with_current_identity(
        &identity,
        &person_id,
        &workspace_id,
        projection_epoch,
        || {
            state.with_reserved_projection(
                &person_id,
                &workspace_id,
                &request.payload.use_id,
                |component_id, instance_id| {
                    let instance = components.resource_reserved_instance(
                        &person_id,
                        &workspace_id,
                        instance_id,
                        &request.payload.use_id,
                    )?;
                    if instance.component_id != component_id {
                        return Err("resource.use_projection_unavailable");
                    }
                    let activate = CommandEnvelope::new(
                        request
                            .trace
                            .child(random_hex(8)?)
                            .map_err(|_| "desktop.trace_unavailable")?,
                        format!("resource-use-project-{}", random_hex(8)?),
                        COMPONENT_VIEW_ACTIVATE_COMMAND,
                        ComponentViewActivateRequest {
                            instance_id: instance.instance_id,
                            view_id: request.payload.view_id.clone(),
                            logical_desktop_id: request.payload.logical_desktop_id.clone(),
                            viewport_style_id: request.payload.viewport_style_id.clone(),
                            expected_instance_revision: instance.revision,
                        },
                    )
                    .map_err(|_| "component.view_activate_invalid")?;
                    let response = components.handle_resource_reserved_activate(
                        activate,
                        Some((person_id.clone(), workspace_id.clone())),
                        &request.payload.use_id,
                    )?;
                    match response.outcome {
                        CommandOutcome::Succeeded { data } => Ok(data),
                        _ => Err("resource.use_projection_failed"),
                    }
                },
            )
        },
    )?;
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, binding)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub async fn resource_manager_use_prepare(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopResourceUseState>,
    manager: State<'_, DesktopResourceManagerState>,
    components: State<'_, DesktopComponentState>,
    media_sources: State<'_, DesktopMediaSourceState>,
    request: CommandEnvelope<ResourceUsePrepareRequest>,
) -> Result<CommandResponseEnvelope<ResourceUsePrepareResult>, &'static str> {
    validate_request(&request, RESOURCE_MANAGER_USE_PREPARE_COMMAND)?;
    if request.payload.validate().is_err() {
        return failed_response(request, "resource.use_request_invalid");
    }
    let request_epoch = state.current_identity_epoch();
    let Some((person_id, workspace_id)) = identity.authenticated_component_context()? else {
        return failed_response(request, "identity.authentication_required");
    };
    let _ = state.reap_expired(&app);
    let now = unix_time_ms()?;
    let begin = match state.with_current_identity(
        &identity,
        &person_id,
        &workspace_id,
        request_epoch,
        || state.begin_prepare(&person_id, &workspace_id, &request.payload, now),
    ) {
        Ok(begin) => begin,
        Err(code) => return failed_response(request, code),
    };
    if let BeginPrepare::Existing(snapshot) = begin {
        let trace = request
            .trace
            .child(random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        return CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable");
    }
    let BeginPrepare::Reserved(use_id) = begin else {
        unreachable!();
    };
    let outcome = prepare_use(
        &app,
        &identity,
        &state,
        &manager,
        &components,
        &media_sources,
        &person_id,
        &workspace_id,
        &request.payload,
        &use_id,
        &request.trace,
    )
    .await;
    let (snapshot, plan) = match outcome {
        Ok(value) => value,
        Err(failure) => {
            state.fail_prepare(&use_id, failure.ledger_error_code(), unix_time_ms()?);
            return failed_response_with_details(
                request,
                failure.code,
                failure.cause_code,
                failure.max_instances,
            );
        }
    };
    let snapshot =
        match state.finish_prepare(&use_id, snapshot.clone(), plan.clone(), unix_time_ms()?) {
            Ok(snapshot) => snapshot,
            Err(code) => {
                let cleanup_result = cleanup_uncommitted_plan(
                    &manager,
                    &components,
                    &media_sources,
                    &person_id,
                    &workspace_id,
                    &snapshot,
                    &plan,
                    &request.trace,
                );
                if let Ok(operation) = state.operation_for_owner(&person_id, &workspace_id, &use_id)
                {
                    let _ = state.finish_expired_cleanup(&operation, cleanup_result);
                }
                return failed_response(request, code);
            }
        };
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub async fn resource_manager_use_commit(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    state: State<'_, DesktopResourceUseState>,
    components: State<'_, DesktopComponentState>,
    file_picker: State<'_, DesktopFilePickerState>,
    request: CommandEnvelope<ResourceUseIdRequest>,
) -> Result<CommandResponseEnvelope<ResourceUseCommitResult>, &'static str> {
    validate_request(&request, RESOURCE_MANAGER_USE_COMMIT_COMMAND)?;
    if request.payload.validate().is_err() {
        return failed_response(request, "resource.use_request_invalid");
    }
    let Some((person_id, workspace_id)) = identity.authenticated_component_context()? else {
        return failed_response(request, "identity.authentication_required");
    };
    let _ = state.reap_expired(&app);
    let started_at = unix_time_ms()?;
    let operation = match state.begin_commit(
        &person_id,
        &workspace_id,
        &request.payload.use_id,
        started_at,
    ) {
        Ok(operation) => operation,
        Err(code) => return failed_response(request, code),
    };
    if matches!(
        operation.snapshot.phase,
        ResourceUsePhase::Opening | ResourceUsePhase::Queued | ResourceUsePhase::Completed
    ) {
        let trace = request
            .trace
            .child(random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        return CommandResponseEnvelope::succeeded(trace, request.command_id, operation.snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable");
    }
    let result = async {
        match operation
            .plan
            .as_ref()
            .ok_or("resource.use_plan_unavailable")?
        {
            ResourceUseExecutionPlan::Media {
                source,
                instance_policy,
                requested_instance_id,
            } => state.with_current_identity(
                &identity,
                &person_id,
                &workspace_id,
                operation.identity_epoch,
                || {
                    let ticket = media::ticket(
                        &operation.snapshot.use_id,
                        source,
                        *instance_policy,
                        requested_instance_id,
                    )?;
                    state.store_module_ticket(&operation.snapshot.use_id, ticket.clone())?;
                    Ok((ResourceUsePhase::Opening, None, None, Some(ticket)))
                },
            ),
            ResourceUseExecutionPlan::Module {
                module_id,
                source_id,
                instance_policy,
                requested_instance_id,
                source,
            } => state.with_current_identity(
                &identity,
                &person_id,
                &workspace_id,
                operation.identity_epoch,
                || {
                    let manager = app.state::<DesktopResourceManagerState>();
                    let ticket = materialize_module_ticket(
                        &manager,
                        &person_id,
                        module_id,
                        source_id,
                        &operation.snapshot.use_id,
                        *instance_policy,
                        requested_instance_id,
                        source,
                    )?;
                    if let Err(code) =
                        state.store_module_ticket(&operation.snapshot.use_id, ticket.clone())
                    {
                        let _ = revoke_module_ticket(&manager, &ticket);
                        return Err(code);
                    }
                    Ok((ResourceUsePhase::Opening, None, None, Some(ticket)))
                },
            ),
            ResourceUseExecutionPlan::Component {
                component_id,
                tool_id,
                instance_id,
                command,
                network_stream_token,
                provider_ref,
            } => {
                state.with_current_identity(
                    &identity,
                    &person_id,
                    &workspace_id,
                    operation.identity_epoch,
                    || Ok(()),
                )?;
                let commands = components.command_service();
                let expected_revision = wait_for_use_control_revision(|| {
                    commands.control_revision(instance_id, &person_id, &workspace_id)
                })
                .await?;
                state.with_current_identity(
                    &identity,
                    &person_id,
                    &workspace_id,
                    operation.identity_epoch,
                    || Ok(()),
                )?;
                let manager = app.state::<DesktopResourceManagerState>();
                let media_sources = app.state::<DesktopMediaSourceState>();
                let materialized = materialize_component_command(&manager, &person_id, command)?;
                let dispatch_result = state.with_current_identity(
                    &identity,
                    &person_id,
                    &workspace_id,
                    operation.identity_epoch,
                    || {
                        if let Some(token) = network_stream_token.as_ref() {
                            media_sources
                                .register_network_stream_token(token.clone(), unix_time_ms()?)?;
                        }
                        if let Some(expires_at) = materialized.reference_expires_at_unix_ms {
                            [
                                materialized.read_reference_id.as_deref(),
                                materialized.write_reference_id.as_deref(),
                            ]
                            .into_iter()
                            .flatten()
                            .try_for_each(|reference_id| {
                                file_picker.bind_existing_component_reference(
                                    reference_id,
                                    &person_id,
                                    component_id,
                                    instance_id,
                                    expires_at,
                                    unix_time_ms()?,
                                )
                            })?;
                        }
                        if operation.snapshot.created_instance {
                            components.promote_transient_instance(
                                &person_id,
                                &workspace_id,
                                instance_id,
                                &operation.snapshot.use_id,
                            )?;
                        }
                        let enqueue = || {
                            commands.enqueue(
                                component_id,
                                tool_id,
                                instance_id,
                                expected_revision,
                                materialized.command.clone(),
                                &person_id,
                                &workspace_id,
                            )
                        };
                        if operation.snapshot.created_instance {
                            components.commit_resource_reservation(
                                &person_id,
                                &workspace_id,
                                instance_id,
                                &operation.snapshot.use_id,
                                enqueue,
                            )
                        } else {
                            enqueue()
                        }
                    },
                );
                match dispatch_result {
                    Ok(command) => Ok((
                        ResourceUsePhase::Queued,
                        Some(command.command_id),
                        None,
                        None,
                    )),
                    Err(code) => {
                        if let Some(provider_ref) = provider_ref {
                            let _ =
                                media_sources.revoke_network_stream_token(provider_ref, &person_id);
                        }
                        for reference_id in [
                            materialized.read_reference_id.as_deref(),
                            materialized.write_reference_id.as_deref(),
                        ]
                        .into_iter()
                        .flatten()
                        {
                            let _ = file_picker.release_bound_component_reference(
                                reference_id,
                                &person_id,
                                component_id,
                                instance_id,
                            );
                            let _ = manager.file_registry().revoke_reference(reference_id);
                        }
                        Err(code)
                    }
                }
            }
            ResourceUseExecutionPlan::Browser { url } => state.with_current_identity(
                &identity,
                &person_id,
                &workspace_id,
                operation.identity_epoch,
                || {
                    let browser = app.state::<DesktopBrowserState>();
                    let browser_context = authenticated_browser_context(&identity)?;
                    let create = CommandEnvelope::new(
                        request
                            .trace
                            .child(random_hex(8)?)
                            .map_err(|_| "desktop.trace_unavailable")?,
                        format!("resource-use-browser-{}", random_hex(8)?),
                        BROWSER_CREATE_COMMAND,
                        BrowserCreateRequest {
                            initial_url: Some(url.clone()),
                        },
                    )
                    .map_err(|_| "resource.use_browser_request_invalid")?;
                    let response = browser.handle_create(
                        create,
                        browser_context,
                        mode.personal_browser_available()?,
                    )?;
                    match response.outcome {
                        CommandOutcome::Succeeded { data } => {
                            let instance = data
                                .instances
                                .iter()
                                .max_by_key(|instance| instance.created_at_unix_ms)
                                .cloned()
                                .ok_or("resource.use_browser_create_failed")?;
                            let _ = app.emit_to("main", BROWSER_RUNTIME_CHANGED_CHANNEL, data);
                            let _ = app.emit_to(
                                "main",
                                BROWSER_WINDOW_OPEN_REQUEST_CHANNEL,
                                instance.clone(),
                            );
                            Ok((
                                ResourceUsePhase::Completed,
                                None,
                                Some(instance.browser_instance_id),
                                None,
                            ))
                        }
                        _ => Err("resource.use_browser_create_failed"),
                    }
                },
            ),
            ResourceUseExecutionPlan::Unsupported => {
                Ok((ResourceUsePhase::Completed, None, None, None))
            }
        }
    }
    .await;
    let (phase, command_id, browser_id, module_ticket) = match result {
        Ok(value) => value,
        Err(code) => {
            let cleanup_result = state.with_cleanup_transition(|| {
                cleanup_operation(
                    &app,
                    &mode,
                    app.state::<DesktopResourceManagerState>().inner(),
                    &components,
                    &file_picker,
                    app.state::<DesktopMediaSourceState>().inner(),
                    &operation,
                    &request.trace,
                )
            });
            state.finish_failed_commit_cleanup(
                &request.payload.use_id,
                code,
                cleanup_result,
                unix_time_ms().unwrap_or(started_at),
            );
            return failed_response(request, code);
        }
    };
    let snapshot = match state.finish_commit(
        &request.payload.use_id,
        phase,
        command_id,
        browser_id,
        unix_time_ms().unwrap_or(started_at),
    ) {
        Ok(snapshot) => snapshot,
        Err(code) => {
            if let Some(ticket) = module_ticket {
                let _ = revoke_module_ticket(
                    app.state::<DesktopResourceManagerState>().inner(),
                    &ticket,
                );
            }
            return failed_response(request, code);
        }
    };
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub fn resource_manager_use_module_references_release(
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopResourceUseState>,
    manager: State<'_, DesktopResourceManagerState>,
    request: CommandEnvelope<ResourceUseModuleReferenceReleaseRequest>,
) -> Result<CommandResponseEnvelope<ResourceUseModuleReferenceReleaseResult>, &'static str> {
    validate_request(
        &request,
        RESOURCE_MANAGER_USE_MODULE_REFERENCES_RELEASE_COMMAND,
    )?;
    if request.payload.validate().is_err() {
        return failed_response(request, "resource.use_request_invalid");
    }
    let Some((person_id, workspace_id)) = identity.authenticated_component_context()? else {
        return failed_response(request, "identity.authentication_required");
    };
    let operation =
        match state.operation_for_owner(&person_id, &workspace_id, &request.payload.use_id) {
            Ok(operation) => operation,
            Err(code) => return failed_response(request, code),
        };
    let result = state.with_current_identity(
        &identity,
        &person_id,
        &workspace_id,
        operation.identity_epoch,
        || {
            state.release_module_references(&person_id, &workspace_id, &request.payload, |ticket| {
                revoke_module_ticket(&manager, ticket)
            })
        },
    );
    let result = match result {
        Ok(result) => result,
        Err(code) => return failed_response(request, code),
    };
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub fn resource_manager_use_module_open_result(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopResourceUseState>,
    manager: State<'_, DesktopResourceManagerState>,
    request: CommandEnvelope<ResourceUseModuleOpenResultRequest>,
) -> Result<CommandResponseEnvelope<ResourceUseSnapshot>, &'static str> {
    validate_request(&request, RESOURCE_MANAGER_USE_MODULE_OPEN_RESULT_COMMAND)?;
    if request.payload.validate().is_err() {
        return failed_response(request, "resource.use_request_invalid");
    }
    let Some((person_id, workspace_id)) = identity.authenticated_component_context()? else {
        return failed_response(request, "identity.authentication_required");
    };
    let operation =
        match state.operation_for_owner(&person_id, &workspace_id, &request.payload.use_id) {
            Ok(operation) => operation,
            Err(code) => return failed_response(request, code),
        };
    let result = state.with_current_identity(
        &identity,
        &person_id,
        &workspace_id,
        operation.identity_epoch,
        || {
            if operation.snapshot.module_open_result.is_none()
                && operation.snapshot.module_id.as_deref() == Some(NOTEBOOK_MODULE_ID)
                && let ResourceUseModuleOpenResult::Opened { session_id, .. } =
                    &request.payload.result
            {
                let ticket = operation
                    .snapshot
                    .module_open_ticket
                    .as_ref()
                    .filter(|ticket| ticket.ticket_id == request.payload.ticket_id)
                    .ok_or("resource.use_module_ticket_mismatch")?;
                let ResourceUseModuleSource::OriginalFile {
                    read_reference_id,
                    write_reference_id,
                    ..
                } = &ticket.source
                else {
                    return Err("resource.use_module_ticket_mismatch");
                };
                let scope = identity
                    .authenticated_interconnect_scope()?
                    .ok_or("identity.authentication_required")?;
                identity.check_interconnect_scope(&scope)?;
                app.state::<crate::notebook_source::DesktopNotebookSourceState>()
                    .validate_opened_binding(
                        &scope,
                        session_id,
                        read_reference_id,
                        write_reference_id.as_deref(),
                    )?;
                identity.check_interconnect_scope(&scope)?;
            }
            state.finish_module_open(
                &person_id,
                &workspace_id,
                &request.payload,
                unix_time_ms()?,
                |ticket, lease| {
                    if let Some(lease) = lease {
                        media::release_lease(
                            &app.state::<DesktopMediaSourceState>(),
                            &person_id,
                            &workspace_id,
                            lease,
                        )?;
                    }
                    revoke_module_ticket(&manager, ticket)
                },
            )
        },
    );
    let snapshot = match result {
        Ok(snapshot) => snapshot,
        Err(code) => return failed_response(request, code),
    };
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn resource_manager_use_cancel(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    state: State<'_, DesktopResourceUseState>,
    manager: State<'_, DesktopResourceManagerState>,
    components: State<'_, DesktopComponentState>,
    file_picker: State<'_, DesktopFilePickerState>,
    media_sources: State<'_, DesktopMediaSourceState>,
    request: CommandEnvelope<ResourceUseIdRequest>,
) -> Result<CommandResponseEnvelope<ResourceUseCancelResult>, &'static str> {
    validate_request(&request, RESOURCE_MANAGER_USE_CANCEL_COMMAND)?;
    if request.payload.validate().is_err() {
        return Err("resource.use_request_invalid");
    }
    let Some((person_id, workspace_id)) = identity.authenticated_component_context()? else {
        return Err("identity.authentication_required");
    };
    let _ = state.reap_expired(&app);
    let result = state.cancel_with_cleanup(
        &person_id,
        &workspace_id,
        &request.payload.use_id,
        unix_time_ms()?,
        |operation| {
            state.with_current_identity(
                &identity,
                &person_id,
                &workspace_id,
                operation.identity_epoch,
                || {
                    cleanup_operation(
                        &app,
                        &mode,
                        &manager,
                        &components,
                        &file_picker,
                        &media_sources,
                        operation,
                        &request.trace,
                    )
                },
            )
        },
    )?;
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub async fn resource_manager_use_status(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopResourceUseState>,
    request: CommandEnvelope<ResourceUseIdRequest>,
) -> Result<CommandResponseEnvelope<ResourceUseStatusResult>, &'static str> {
    validate_request(&request, RESOURCE_MANAGER_USE_STATUS_COMMAND)?;
    if request.payload.validate().is_err() {
        return failed_response(request, "resource.use_request_invalid");
    }
    let Some((person_id, workspace_id)) = identity.authenticated_component_context()? else {
        return failed_response(request, "identity.authentication_required");
    };
    let _ = state.reap_expired(&app);
    let snapshot =
        match state.operation_for_owner(&person_id, &workspace_id, &request.payload.use_id) {
            Ok(operation) => operation.snapshot,
            Err(code) => return failed_response(request, code),
        };
    let trace = request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[allow(clippy::too_many_arguments)]
fn cleanup_operation(
    app: &AppHandle,
    _mode: &DesktopModeState,
    manager: &DesktopResourceManagerState,
    components: &DesktopComponentState,
    _file_picker: &DesktopFilePickerState,
    media_sources: &DesktopMediaSourceState,
    operation: &ResourceUseOperation,
    _trace: &yichen_contracts::TraceContext,
) -> Result<(), &'static str> {
    if let Some(plan) = &operation.plan {
        match plan {
            ResourceUseExecutionPlan::Media { .. } => {
                if let Some(lease) = &operation.module_media_lease {
                    media::release_lease(
                        media_sources,
                        &operation.person_id,
                        &operation.workspace_id,
                        lease,
                    )?;
                }
            }
            ResourceUseExecutionPlan::Module { .. } => {
                // A ticket owns only its new references, never the module session.
                if let Some(ticket) = &operation.snapshot.module_open_ticket {
                    revoke_module_ticket(manager, ticket)?;
                }
            }
            ResourceUseExecutionPlan::Component {
                instance_id,
                provider_ref,
                ..
            } => {
                let mut cleanup_error = None;
                if let Some(provider_ref) = provider_ref {
                    if let Err(code) = media_sources
                        .revoke_network_stream_token(provider_ref, &operation.person_id)
                    {
                        cleanup_error = Some(code);
                    }
                }
                if operation.snapshot.created_instance {
                    if let Err(code) = destroy_component_instance(
                        components,
                        &operation.person_id,
                        &operation.workspace_id,
                        instance_id,
                        &operation.snapshot.use_id,
                    ) {
                        cleanup_error.get_or_insert(code);
                    }
                }
                if let Some(code) = cleanup_error {
                    return Err(code);
                }
            }
            ResourceUseExecutionPlan::Browser { .. } => {
                if let Some(browser_instance_id) = &operation.snapshot.browser_instance_id {
                    let browser = app.state::<DesktopBrowserState>();
                    browser.cleanup_owned_surface(
                        app,
                        &operation.person_id,
                        browser_instance_id,
                    )?;
                }
            }
            ResourceUseExecutionPlan::Unsupported => {}
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cleanup_uncommitted_plan(
    _manager: &DesktopResourceManagerState,
    components: &DesktopComponentState,
    media_sources: &DesktopMediaSourceState,
    person_id: &str,
    workspace_id: &str,
    snapshot: &ResourceUseSnapshot,
    plan: &ResourceUseExecutionPlan,
    _trace: &yichen_contracts::TraceContext,
) -> Result<(), &'static str> {
    let mut first_error = None;
    if let ResourceUseExecutionPlan::Component {
        instance_id,
        provider_ref,
        ..
    } = plan
    {
        if let Some(provider_ref) = provider_ref {
            if let Err(code) = media_sources.revoke_network_stream_token(provider_ref, person_id) {
                first_error.get_or_insert(code);
            }
        }
        if snapshot.created_instance {
            if let Err(code) = destroy_component_instance(
                components,
                person_id,
                workspace_id,
                instance_id,
                &snapshot.use_id,
            ) {
                first_error.get_or_insert(code);
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn destroy_component_instance(
    components: &DesktopComponentState,
    person_id: &str,
    workspace_id: &str,
    instance_id: &str,
    reservation_owner: &str,
) -> Result<(), &'static str> {
    let _ = components.destroy_resource_reservation(
        person_id,
        workspace_id,
        instance_id,
        reservation_owner,
    )?;
    Ok(())
}

#[cfg(test)]
#[path = "resource_use_precise_fault_tests.rs"]
mod precise_fault_tests;

#[cfg(all(test, windows))]
#[path = "resource_use_notebook_source_tests.rs"]
mod module_ticket_source_tests;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::component_host::COMPONENT_INSTANCE_CONTROL_COMMAND;
    use yichen_contracts::{ComponentInstanceControlAction, ComponentInstanceControlRequest};

    fn trace() -> yichen_contracts::TraceContext {
        yichen_contracts::TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("valid trace")
    }

    fn request(target: ResourceUseTarget, key: &str) -> ResourceUsePrepareRequest {
        ResourceUsePrepareRequest {
            target,
            idempotency_key: key.to_owned(),
            instance_policy: ResourceUseInstancePolicy::ReuseOrCreate,
            requested_instance_id: None,
        }
    }

    #[test]
    fn registry_routes_notebook_formats_without_component_manifests_or_edit_claims() {
        let registry = ResourceUsePipelineRegistry::new().unwrap();

        let LocalPipeline::Module(audio) = registry.resolve_local(Path::new("track.MP3")).unwrap();
        assert_eq!(audio.pipeline_id, "resource.local.music/v1");
        assert_eq!(audio.module_id, MULTIMEDIA_MODULE_ID);
        assert_eq!(audio.mime_type, "audio/mpeg");

        let LocalPipeline::Module(video) = registry.resolve_local(Path::new("movie.mp4")).unwrap();
        assert_eq!(video.pipeline_id, "resource.local.video/v1");
        assert_eq!(video.module_id, MULTIMEDIA_MODULE_ID);
        assert_eq!(video.mime_type, "video/mp4");

        for path in [
            "page.html",
            "notes.txt",
            "notes.md",
            "book.epub",
            "book.pdf",
            "word.docm",
            "sheet.xlsx",
            "slides.pptx",
            "native.ycnote",
            "native.ycoffice",
            "image.PNG",
            "image.apng",
            "image.avif",
            "image.bmp",
            "image.gif",
            "image.ico",
            "image.jpeg",
            "image.jpg",
            "image.webp",
            "images.cbz",
            "images.zip",
            "word.doc",
            "word.docx",
            "word.dot",
            "word.dotm",
            "word.dotx",
            "word.wps",
            "sheet.xls",
            "sheet.xlsm",
            "sheet.xlt",
            "sheet.xltx",
            "sheet.xltm",
            "sheet.et",
            "sheet.ett",
            "slides.ppt",
            "slides.pptm",
            "slides.pot",
            "slides.potx",
            "slides.potm",
            "slides.pps",
            "slides.ppsx",
            "slides.ppsm",
            "slides.dps",
            "slides.dpt",
            "book.fb2",
            "book.azw",
            "book.azw3",
            "book.mobi",
            "book.prc",
        ] {
            let LocalPipeline::Module(module) = registry.resolve_local(Path::new(path)).unwrap();
            assert_eq!(module.pipeline_id, NOTEBOOK_PIPELINE_ID);
            assert_eq!(module.module_id, NOTEBOOK_MODULE_ID);
            assert_eq!(module.capabilities, vec!["open", "read"]);
        }
        assert!(!registry.pipelines.contains_key("resource.local.reader/v1"));
        for path in [
            "README",
            "folder/",
            "archive.unknown",
            "image.heic",
            "image.raw",
            "image.svg",
            "image.tiff",
        ] {
            assert!(registry.resolve_local(Path::new(path)).is_none(), "{path}");
        }
    }

    #[test]
    fn registry_preserves_finite_notebook_mime_hints() {
        let registry = ResourceUsePipelineRegistry::new().unwrap();
        for (path, expected_mime) in [
            ("notes.TXT", "text/plain"),
            ("book.PDF", "application/pdf"),
            ("photo.PNG", "image/png"),
            ("photo.JPG", "image/jpeg"),
            ("icon.ICO", "image/vnd.microsoft.icon"),
            ("word.WPS", "application/vnd.ms-works"),
            ("images.CBZ", "application/vnd.comicbook+zip"),
            ("images.ZIP", "application/zip"),
        ] {
            let LocalPipeline::Module(route) = registry.resolve_local(Path::new(path)).unwrap();
            assert_eq!(route.module_id, NOTEBOOK_MODULE_ID);
            assert_eq!(route.mime_type, expected_mime);
        }
    }

    fn module_ticket(use_id: &str) -> ResourceUseModuleOpenTicket {
        ResourceUseModuleOpenTicket {
            use_id: use_id.to_owned(),
            ticket_id: "notebook-open-test".to_owned(),
            module_id: NOTEBOOK_MODULE_ID.to_owned(),
            source_id: "notebook-source-test".to_owned(),
            instance_policy: ResourceUseInstancePolicy::ReuseOrCreate,
            requested_instance_id: None,
            source: ResourceUseModuleSource::OriginalFile {
                read_reference_id: "route-read-only".to_owned(),
                write_reference_id: None,
                display_name: "test.txt".to_owned(),
                mime_type: "text/plain".to_owned(),
                size_bytes: 4,
                original_extension: Some("txt".to_owned()),
            },
        }
    }

    fn reserve_module_operation(state: &DesktopResourceUseState, key: &str) -> String {
        let request = request(
            ResourceUseTarget::Local {
                resource_id: 1,
                item_id: None,
            },
            key,
        );
        let BeginPrepare::Reserved(use_id) = state
            .begin_prepare("person", "workspace", &request, 1)
            .unwrap()
        else {
            panic!("new use")
        };
        let mut snapshot = state.shared.lock().unwrap().operations[&use_id]
            .snapshot
            .clone();
        snapshot.route = ResourceUseRoute::Module;
        snapshot.module_id = Some(NOTEBOOK_MODULE_ID.to_owned());
        state
            .finish_prepare(
                &use_id,
                snapshot,
                ResourceUseExecutionPlan::Module {
                    module_id: NOTEBOOK_MODULE_ID.to_owned(),
                    source_id: "notebook-source-test".to_owned(),
                    instance_policy: ResourceUseInstancePolicy::ReuseOrCreate,
                    requested_instance_id: None,
                    source: Box::new(ResourceUseLocalModuleSource {
                        package_root: PathBuf::from("fixture"),
                        target_path: PathBuf::from("fixture/test.txt"),
                        display_name: "test.txt".to_owned(),
                        mime_type: "text/plain".to_owned(),
                        source_fence: LocalSourceFence {
                            size_bytes: 4,
                            modified_at_unix_nanos: None,
                            created_at_unix_nanos: None,
                            #[cfg(windows)]
                            windows_creation_time: 0,
                            #[cfg(windows)]
                            windows_last_write_time: 0,
                        },
                    }),
                },
                2,
            )
            .unwrap();
        use_id
    }

    #[test]
    fn multimedia_open_requires_native_owner_receipt_and_failure_releases_only_its_lease() {
        let state = DesktopResourceUseState::new().unwrap();
        let use_id = reserve_module_operation(&state, "media-receipt");
        state
            .begin_commit("person", "workspace", &use_id, 3)
            .unwrap();
        let mut ticket = module_ticket(&use_id);
        ticket.module_id = MULTIMEDIA_MODULE_ID.to_owned();
        ticket.source = ResourceUseModuleSource::Media {
            media_kind: MediaSourceKind::Audio,
            display_name: "track.wav".to_owned(),
            mime_type: "audio/wav".to_owned(),
            queue: vec![],
        };
        state.store_module_ticket(&use_id, ticket.clone()).unwrap();
        state
            .finish_commit(&use_id, ResourceUsePhase::Opening, None, None, 4)
            .unwrap();
        state
            .shared
            .lock()
            .unwrap()
            .operations
            .get_mut(&use_id)
            .unwrap()
            .snapshot
            .module_id = Some(MULTIMEDIA_MODULE_ID.to_owned());
        let receipt = ResourceUseModuleOpenResultRequest {
            use_id: use_id.clone(),
            ticket_id: ticket.ticket_id,
            result: ResourceUseModuleOpenResult::Opened {
                instance_id: "media-one".to_owned(),
                session_id: "source-one".to_owned(),
                capabilities: vec!["open".to_owned(), "play".to_owned()],
                reference_ownership: ResourceUseModuleReferenceOwnership::Transferred,
            },
        };
        assert_eq!(
            state.finish_module_open("person", "workspace", &receipt, 5, |_, _| panic!(
                "no lease"
            )),
            Err("resource.use_module_source_unconfirmed")
        );
        state
            .shared
            .lock()
            .unwrap()
            .operations
            .get_mut(&use_id)
            .unwrap()
            .module_media_lease = Some(media::ModuleMediaLease {
            instance_id: "media-one".to_owned(),
            result: yichen_contracts::ResourceUseModuleMediaOpenResult {
                source: yichen_contracts::MediaSourceOpenResult {
                    source_id: "source-one".to_owned(),
                    url: "http://yichen-media.localhost/source-one".to_owned(),
                    display_name: "track.wav".to_owned(),
                    mime_type: "audio/wav".to_owned(),
                    content_fingerprint: None,
                    size_bytes: 128,
                    expires_at_unix_ms: 1000,
                },
                lyrics_lrc: None,
                lyrics_tlrc: None,
                danmaku_cid: None,
            },
        });
        let mut forged = receipt.clone();
        if let ResourceUseModuleOpenResult::Opened { instance_id, .. } = &mut forged.result {
            *instance_id = "other-instance".to_owned();
        }
        assert_eq!(
            state.finish_module_open("person", "workspace", &forged, 5, |_, _| panic!(
                "wrong owner"
            )),
            Err("resource.use_module_source_mismatch")
        );
        let failed = ResourceUseModuleOpenResultRequest {
            result: ResourceUseModuleOpenResult::Failed {
                error_code: "media.decode_failed".to_owned(),
            },
            ..receipt
        };
        let mut released = false;
        let finished = state
            .finish_module_open("person", "workspace", &failed, 6, |_, lease| {
                assert_eq!(lease.unwrap().result.source.source_id, "source-one");
                released = true;
                Ok(())
            })
            .unwrap();
        assert!(released);
        assert_eq!(finished.phase, ResourceUsePhase::Failed);
        state
            .finish_module_open("person", "workspace", &failed, 7, |_, _| {
                panic!("idempotent receipt does not re-release")
            })
            .unwrap();
    }

    #[test]
    fn module_open_is_not_completed_until_exact_ready_receipt_and_cannot_destroy_session() {
        let state = DesktopResourceUseState::new().unwrap();
        let use_id = reserve_module_operation(&state, "module-ready");
        let prepared = state
            .operation_for_owner("person", "workspace", &use_id)
            .unwrap();
        assert!(prepared.snapshot.instance_id.is_none());
        assert!(!prepared.snapshot.created_instance);
        state
            .begin_commit("person", "workspace", &use_id, 3)
            .unwrap();
        let ticket = module_ticket(&use_id);
        state.store_module_ticket(&use_id, ticket.clone()).unwrap();
        let opening = state
            .finish_commit(&use_id, ResourceUsePhase::Opening, None, None, 4)
            .unwrap();
        assert_eq!(opening.phase, ResourceUsePhase::Opening);
        assert!(opening.module_open_result.is_none());
        assert!(
            state
                .shared
                .lock()
                .unwrap()
                .active_targets
                .values()
                .any(|id| id == &use_id)
        );
        let receipt = ResourceUseModuleOpenResultRequest {
            use_id: use_id.clone(),
            ticket_id: ticket.ticket_id,
            result: ResourceUseModuleOpenResult::Opened {
                instance_id: "existing-module-instance".to_owned(),
                session_id: "existing-file-session".to_owned(),
                capabilities: vec!["read".to_owned()],
                reference_ownership: ResourceUseModuleReferenceOwnership::Transferred,
            },
        };
        let mut wrong = receipt.clone();
        wrong.ticket_id = "other-ticket".to_owned();
        assert_eq!(
            state.finish_module_open("person", "workspace", &wrong, 5, |_, _| panic!(
                "wrong ticket cannot release anything"
            )),
            Err("resource.use_module_ticket_mismatch")
        );
        let completed = state
            .finish_module_open("person", "workspace", &receipt, 5, |_, _| {
                panic!("ready refs transfer to the module")
            })
            .unwrap();
        assert_eq!(completed.phase, ResourceUsePhase::Completed);
        assert_eq!(completed.capabilities, vec!["read"]);
        assert_eq!(
            state
                .finish_module_open("person", "workspace", &receipt, 6, |_, _| panic!(
                    "idempotent success does not revoke references"
                ))
                .unwrap(),
            completed
        );
        let mut release = ResourceUseModuleReferenceReleaseRequest {
            use_id: use_id.clone(),
            ticket_id: "notebook-open-test".to_owned(),
            session_id: Some("wrong-session".to_owned()),
        };
        assert_eq!(
            state.release_module_references("person", "workspace", &release, |_| panic!(
                "wrong session cannot release references"
            )),
            Err("resource.use_module_session_mismatch")
        );
        release.session_id = Some("existing-file-session".to_owned());
        assert!(
            state
                .release_module_references("person", "workspace", &release, |_| Ok(()))
                .unwrap()
                .released
        );
        assert!(
            !state
                .release_module_references("person", "workspace", &release, |_| panic!(
                    "release is idempotent"
                ))
                .unwrap()
                .released
        );
        let cancelled = state
            .cancel_with_cleanup("person", "workspace", &use_id, 7, |_| {
                panic!("successful module session is not a resource reservation")
            })
            .unwrap();
        assert!(!cancelled.cancelled);
    }

    #[test]
    fn prepared_module_cancel_releases_only_the_operation_and_opening_ticket_expires() {
        let state = DesktopResourceUseState::new().unwrap();
        let use_id = reserve_module_operation(&state, "module-cancel");
        let mut cleanups = 0;
        let cancelled = state
            .cancel_with_cleanup("person", "workspace", &use_id, 3, |operation| {
                cleanups += 1;
                assert!(operation.snapshot.component_id.is_none());
                assert!(operation.snapshot.instance_id.is_none());
                assert!(operation.snapshot.module_open_ticket.is_none());
                Ok(())
            })
            .unwrap();
        assert!(cancelled.cancelled);
        assert_eq!(cleanups, 1);
        let second = reserve_module_operation(&state, "module-expire");
        state
            .begin_commit("person", "workspace", &second, 4)
            .unwrap();
        state
            .store_module_ticket(&second, module_ticket(&second))
            .unwrap();
        state
            .finish_commit(&second, ResourceUsePhase::Opening, None, None, 5)
            .unwrap();
        assert!(
            state
                .claim_expired(5 + RESOURCE_USE_PREPARE_LEASE_MS - 1)
                .unwrap()
                .is_empty()
        );
        let expired = state
            .claim_expired(5 + RESOURCE_USE_PREPARE_LEASE_MS)
            .unwrap();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].snapshot.use_id, second);
        assert!(expired[0].snapshot.module_open_ticket.is_some());
    }

    #[test]
    fn module_ticket_contains_scoped_real_references_and_cancel_revokes_only_its_refs() {
        let parent = std::env::current_dir().unwrap().join(".tmp");
        std::fs::create_dir_all(&parent).unwrap();
        let parent = parent.canonicalize().unwrap();
        let root = parent.join(format!("resource-module-{}", random_hex(8).unwrap()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("workbook.xlsx");
        std::fs::write(&path, b"isolated source fixture").unwrap();
        let registry = Arc::new(yichen_files::ControlledFileRegistry::default());
        let manager = DesktopResourceManagerState::new(Arc::clone(&registry), root.join("managed"));
        let source = ResourceUseLocalModuleSource {
            package_root: root.clone(),
            target_path: path.clone(),
            display_name: "workbook.xlsx".to_owned(),
            mime_type: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                .to_owned(),
            source_fence: local_source_fence(&path).unwrap(),
        };
        let state = DesktopResourceUseState::new().unwrap();
        let use_id = reserve_module_operation(&state, "module-native-failure");
        let first = materialize_module_ticket(
            &manager,
            "person",
            NOTEBOOK_MODULE_ID,
            "source-workbook",
            &use_id,
            ResourceUseInstancePolicy::ReuseOrCreate,
            &None,
            &source,
        )
        .unwrap();
        let existing = materialize_module_ticket(
            &manager,
            "person",
            NOTEBOOK_MODULE_ID,
            "source-workbook",
            "use-existing",
            ResourceUseInstancePolicy::ReuseOrCreate,
            &None,
            &source,
        )
        .unwrap();
        let ResourceUseModuleSource::OriginalFile {
            read_reference_id,
            write_reference_id,
            ..
        } = &first.source
        else {
            panic!("expected original file ticket");
        };
        let ResourceUseModuleSource::OriginalFile {
            read_reference_id: existing_read,
            ..
        } = &existing.source
        else {
            panic!("expected original file ticket");
        };
        let scope = FileAccessScope::new("person".to_owned(), None).unwrap();
        let now = unix_time_ms().unwrap();
        assert_eq!(
            registry
                .resolve(
                    read_reference_id,
                    &scope,
                    yichen_contracts::FileReferenceCapability::Read,
                    now
                )
                .unwrap()
                .as_path(),
            path
        );
        assert!(
            write_reference_id.is_some(),
            "Write candidate is not gated by an edit-extension whitelist"
        );
        assert!(
            registry
                .resolve(
                    read_reference_id,
                    &FileAccessScope::new("other".to_owned(), None).unwrap(),
                    yichen_contracts::FileReferenceCapability::Read,
                    now
                )
                .is_err()
        );
        state
            .begin_commit("person", "workspace", &use_id, 3)
            .unwrap();
        state.store_module_ticket(&use_id, first.clone()).unwrap();
        state
            .finish_commit(&use_id, ResourceUsePhase::Opening, None, None, 4)
            .unwrap();
        let failed = ResourceUseModuleOpenResultRequest {
            use_id: use_id.clone(),
            ticket_id: first.ticket_id.clone(),
            result: ResourceUseModuleOpenResult::Failed {
                error_code: "notebook.open_failed".to_owned(),
            },
        };
        let snapshot = state
            .finish_module_open("person", "workspace", &failed, 5, |ticket, _| {
                revoke_module_ticket(&manager, ticket)
            })
            .unwrap();
        assert_eq!(snapshot.phase, ResourceUsePhase::Failed);
        state
            .finish_module_open("person", "workspace", &failed, 6, |_, _| {
                panic!("failed receipt retry must not release another ticket")
            })
            .unwrap();
        assert!(
            registry
                .resolve(
                    read_reference_id,
                    &scope,
                    yichen_contracts::FileReferenceCapability::Read,
                    now
                )
                .is_err()
        );
        assert!(
            registry
                .resolve(
                    existing_read,
                    &scope,
                    yichen_contracts::FileReferenceCapability::Read,
                    now
                )
                .is_ok(),
            "failed new opening cannot revoke an existing session's separately issued references"
        );
        let reuse_id = reserve_module_operation(&state, "module-native-reuse");
        let reuse = materialize_module_ticket(
            &manager,
            "person",
            NOTEBOOK_MODULE_ID,
            "source-workbook",
            &reuse_id,
            ResourceUseInstancePolicy::ReuseOrCreate,
            &None,
            &source,
        )
        .unwrap();
        state
            .begin_commit("person", "workspace", &reuse_id, 3)
            .unwrap();
        state.store_module_ticket(&reuse_id, reuse.clone()).unwrap();
        state
            .finish_commit(&reuse_id, ResourceUsePhase::Opening, None, None, 4)
            .unwrap();
        let ready = ResourceUseModuleOpenResultRequest {
            use_id: reuse_id,
            ticket_id: reuse.ticket_id.clone(),
            result: ResourceUseModuleOpenResult::Opened {
                instance_id: "existing-module-instance".to_owned(),
                session_id: "existing-source-session".to_owned(),
                capabilities: vec!["read".to_owned()],
                reference_ownership: ResourceUseModuleReferenceOwnership::Unused,
            },
        };
        state
            .finish_module_open("person", "workspace", &ready, 5, |ticket, _| {
                revoke_module_ticket(&manager, ticket)
            })
            .unwrap();
        let ResourceUseModuleSource::OriginalFile {
            read_reference_id: unused_read,
            ..
        } = &reuse.source
        else {
            panic!("expected original file ticket");
        };
        assert!(
            registry
                .resolve(
                    unused_read,
                    &scope,
                    yichen_contracts::FileReferenceCapability::Read,
                    now
                )
                .is_err()
        );
        assert!(
            registry
                .resolve(
                    existing_read,
                    &scope,
                    yichen_contracts::FileReferenceCapability::Read,
                    now
                )
                .is_ok(),
            "acknowledged reuse discards only the fresh, unused ticket"
        );
        std::fs::write(&path, b"changed").unwrap();
        assert_eq!(
            materialize_module_ticket(
                &manager,
                "person",
                NOTEBOOK_MODULE_ID,
                "source-workbook",
                "use-changed",
                ResourceUseInstancePolicy::ReuseOrCreate,
                &None,
                &source
            ),
            Err("resource.use_source_changed")
        );
        revoke_module_ticket(&manager, &existing).unwrap();
        assert_eq!(root.parent(), Some(parent.as_path()));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn always_create_reports_capacity_when_suspended_instances_fill_component_limit() {
        let components = DesktopComponentState::new().expect("component host");
        let person_id = "person-01";
        let workspace_id = "workspace-01";
        let trace = trace();

        for index in 0..8 {
            let owner = format!("resource-use-capacity-{index}");
            let (instance_id, created) =
                resolve_component_instance(ResolveComponentInstanceInput {
                    components: &components,
                    person_id,
                    workspace_id,
                    component_id: "yichen.inspiration_generator",
                    policy: ResourceUseInstancePolicy::AlwaysCreate,
                    requested_instance_id: None,
                    reservation_owner: &owner,
                    trace: &trace,
                })
                .expect("instance should fit within component capacity");
            assert!(created);
            components
                .promote_transient_instance(person_id, workspace_id, &instance_id, &owner)
                .expect("promote instance");
            components
                .commit_resource_reservation(person_id, workspace_id, &instance_id, &owner, || {
                    Ok(())
                })
                .expect("commit reservation");

            let list = CommandEnvelope::new(
                trace.clone(),
                format!("list-created-{index}"),
                COMPONENT_INSTANCE_LIST_COMMAND,
                ComponentInstanceListRequest {},
            )
            .expect("list envelope");
            let listed = components
                .handle_instance_list(list, Some((person_id.to_owned(), workspace_id.to_owned())))
                .expect("list instances");
            let CommandOutcome::Succeeded { data } = listed.outcome else {
                panic!("instance list should succeed")
            };
            let instance = data
                .instances
                .into_iter()
                .find(|instance| instance.instance_id == instance_id)
                .expect("created instance listed");
            let suspend = CommandEnvelope::new(
                trace.clone(),
                format!("suspend-created-{index}"),
                COMPONENT_INSTANCE_CONTROL_COMMAND,
                ComponentInstanceControlRequest {
                    instance_id: instance_id.clone(),
                    expected_revision: instance.revision,
                    action: ComponentInstanceControlAction::Suspend,
                },
            )
            .expect("suspend envelope");
            components
                .handle_instance_control(
                    suspend,
                    Some((person_id.to_owned(), workspace_id.to_owned())),
                )
                .expect("suspend instance");
        }

        assert_eq!(
            resolve_component_instance(ResolveComponentInstanceInput {
                components: &components,
                person_id,
                workspace_id,
                component_id: "yichen.inspiration_generator",
                policy: ResourceUseInstancePolicy::AlwaysCreate,
                requested_instance_id: None,
                reservation_owner: "resource-use-over-capacity",
                trace: &trace,
            }),
            Err(ResourceUsePrepareFailure::component_capacity(8))
        );
    }

    #[test]
    fn always_create_never_reuses_an_active_instance_when_component_capacity_is_full() {
        let components = DesktopComponentState::new().expect("component host");
        let trace = trace();

        for index in 0..8 {
            let owner = format!("resource-use-active-{index}");
            let (_, created) = resolve_component_instance(ResolveComponentInstanceInput {
                components: &components,
                person_id: "person-01",
                workspace_id: "workspace-01",
                component_id: "yichen.inspiration_generator",
                policy: ResourceUseInstancePolicy::AlwaysCreate,
                requested_instance_id: None,
                reservation_owner: &owner,
                trace: &trace,
            })
            .expect("instance should fit within component capacity");
            assert!(created);
        }

        assert_eq!(
            resolve_component_instance(ResolveComponentInstanceInput {
                components: &components,
                person_id: "person-01",
                workspace_id: "workspace-01",
                component_id: "yichen.inspiration_generator",
                policy: ResourceUseInstancePolicy::AlwaysCreate,
                requested_instance_id: None,
                reservation_owner: "resource-use-active-overflow",
                trace: &trace,
            }),
            Err(ResourceUsePrepareFailure::component_capacity(8))
        );
    }

    #[test]
    fn another_use_cannot_reuse_an_uncommitted_transient_instance() {
        let components = DesktopComponentState::new().expect("component host");
        let trace = trace();
        let (reserved_instance, created) =
            resolve_component_instance(ResolveComponentInstanceInput {
                components: &components,
                person_id: "person-01",
                workspace_id: "workspace-01",
                component_id: "yichen.inspiration_generator",
                policy: ResourceUseInstancePolicy::ReuseOrCreate,
                requested_instance_id: None,
                reservation_owner: "resource-use-first",
                trace: &trace,
            })
            .expect("first reservation");
        assert!(created);
        assert!(
            components
                .is_transient_instance(&reserved_instance)
                .expect("transient kind")
        );
        let ordinary_list = CommandEnvelope::new(
            trace.clone(),
            "ordinary-list-reserved",
            COMPONENT_INSTANCE_LIST_COMMAND,
            ComponentInstanceListRequest {},
        )
        .expect("list envelope");
        let ordinary_list = components
            .handle_instance_list(
                ordinary_list,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            )
            .expect("ordinary list");
        let CommandOutcome::Succeeded { data } = ordinary_list.outcome else {
            panic!("ordinary list should succeed")
        };
        assert!(
            data.instances
                .iter()
                .all(|instance| instance.instance_id != reserved_instance),
            "ordinary discovery must not expose a reserved instance"
        );
        let registration = components
            .catalog_snapshot()
            .expect("catalog")
            .components
            .into_iter()
            .find(|component| component.component_id == "yichen.inspiration_generator")
            .expect("inspiration generator registration");
        let reserved_record = components
            .resource_reserved_instance(
                "person-01",
                "workspace-01",
                &reserved_instance,
                "resource-use-first",
            )
            .expect("owned reservation");
        let ordinary_control = CommandEnvelope::new(
            trace.clone(),
            "ordinary-control-reserved",
            COMPONENT_INSTANCE_CONTROL_COMMAND,
            ComponentInstanceControlRequest {
                instance_id: reserved_instance.clone(),
                expected_revision: reserved_record.revision,
                action: ComponentInstanceControlAction::Suspend,
            },
        )
        .expect("control envelope");
        assert_eq!(
            components.handle_instance_control(
                ordinary_control,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            ),
            Err("component.instance_unavailable"),
            "ordinary controls must not mutate a resource reservation"
        );
        let view_id = registration.default_view_id.clone();
        let viewport_style_id = registration
            .viewport_styles
            .iter()
            .find(|style| style.supported_view_ids.contains(&view_id))
            .expect("viewport style for default view")
            .viewport_style_id
            .clone();
        let ordinary_activate = CommandEnvelope::new(
            trace.clone(),
            "ordinary-activate-reserved",
            COMPONENT_VIEW_ACTIVATE_COMMAND,
            ComponentViewActivateRequest {
                instance_id: reserved_instance.clone(),
                view_id: view_id.clone(),
                logical_desktop_id: "desktop.main".to_owned(),
                viewport_style_id: viewport_style_id.clone(),
                expected_instance_revision: reserved_record.revision,
            },
        )
        .expect("activate envelope");
        assert!(
            components
                .handle_activate(
                    ordinary_activate,
                    Some(("person-01".to_owned(), "workspace-01".to_owned())),
                )
                .is_err(),
            "ordinary activation must not claim a resource reservation"
        );
        let reserved_activate = CommandEnvelope::new(
            trace.clone(),
            "reserved-activate",
            COMPONENT_VIEW_ACTIVATE_COMMAND,
            ComponentViewActivateRequest {
                instance_id: reserved_instance.clone(),
                view_id,
                logical_desktop_id: "desktop.main".to_owned(),
                viewport_style_id,
                expected_instance_revision: reserved_record.revision,
            },
        )
        .expect("activate envelope");
        let reserved_activation = components.handle_resource_reserved_activate(
            reserved_activate,
            Some(("person-01".to_owned(), "workspace-01".to_owned())),
            "resource-use-first",
        );
        assert!(
            reserved_activation.is_ok(),
            "owned reservation must project: {reserved_activation:?}"
        );

        let (second_instance, second_created) =
            resolve_component_instance(ResolveComponentInstanceInput {
                components: &components,
                person_id: "person-01",
                workspace_id: "workspace-01",
                component_id: "yichen.inspiration_generator",
                policy: ResourceUseInstancePolicy::ReuseOrCreate,
                requested_instance_id: None,
                reservation_owner: "resource-use-second",
                trace: &trace,
            })
            .expect("second reservation uses separate capacity");
        assert!(second_created);
        assert_ne!(second_instance, reserved_instance);
        assert!(
            components
                .agent_observation_records("person-01", "workspace-01")
                .expect("persistence observation")
                .is_empty(),
            "uncommitted reservations must not survive as component metadata"
        );
        assert_eq!(
            resolve_component_instance(ResolveComponentInstanceInput {
                components: &components,
                person_id: "person-01",
                workspace_id: "workspace-01",
                component_id: "yichen.inspiration_generator",
                policy: ResourceUseInstancePolicy::Existing,
                requested_instance_id: Some(&reserved_instance),
                reservation_owner: "resource-use-third",
                trace: &trace,
            }),
            Err(ResourceUsePrepareFailure::from(
                "resource.use_instance_unavailable"
            ))
        );

        components
            .promote_transient_instance(
                "person-01",
                "workspace-01",
                &reserved_instance,
                "resource-use-first",
            )
            .expect("commit promotion");
        let promoted_list = CommandEnvelope::new(
            trace.clone(),
            "ordinary-list-promoting",
            COMPONENT_INSTANCE_LIST_COMMAND,
            ComponentInstanceListRequest {},
        )
        .expect("list envelope");
        let promoted_list = components
            .handle_instance_list(
                promoted_list,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            )
            .expect("ordinary list");
        let CommandOutcome::Succeeded { data } = promoted_list.outcome else {
            panic!("ordinary list should succeed")
        };
        assert!(
            data.instances
                .iter()
                .all(|instance| instance.instance_id != reserved_instance)
        );
        assert!(
            !components
                .destroy_resource_reservation(
                    "person-01",
                    "workspace-01",
                    &reserved_instance,
                    "resource-use-wrong-owner",
                )
                .expect("wrong owner is a no-op")
        );
        assert_eq!(
            components.commit_resource_reservation(
                "person-01",
                "workspace-01",
                &reserved_instance,
                "resource-use-first",
                || Err::<(), _>("component.instance_command_revision_busy"),
            ),
            Err("component.instance_command_revision_busy")
        );
        assert!(
            components
                .resource_reserved_instance(
                    "person-01",
                    "workspace-01",
                    &reserved_instance,
                    "resource-use-first",
                )
                .is_ok()
        );
        components
            .commit_resource_reservation(
                "person-01",
                "workspace-01",
                &reserved_instance,
                "resource-use-first",
                || Ok(()),
            )
            .expect("atomic commit visibility");
        assert_eq!(
            components
                .agent_observation_records("person-01", "workspace-01")
                .expect("persistence observation")
                .len(),
            1
        );
        let (reused, created) = resolve_component_instance(ResolveComponentInstanceInput {
            components: &components,
            person_id: "person-01",
            workspace_id: "workspace-01",
            component_id: "yichen.inspiration_generator",
            policy: ResourceUseInstancePolicy::ReuseOrCreate,
            requested_instance_id: None,
            reservation_owner: "resource-use-fourth",
            trace: &trace,
        })
        .expect("promoted instance becomes reusable");
        assert_eq!(reused, reserved_instance);
        assert!(!created);
    }

    #[test]
    fn always_create_does_not_count_destroyed_instances_toward_component_capacity() {
        let components = DesktopComponentState::new().expect("component host");
        let person_id = "person-01";
        let workspace_id = "workspace-01";
        let trace = trace();
        let mut destroyed_instance_ids = Vec::new();

        for index in 0..8 {
            let owner = format!("resource-use-destroy-{index}");
            let (instance_id, created) =
                resolve_component_instance(ResolveComponentInstanceInput {
                    components: &components,
                    person_id,
                    workspace_id,
                    component_id: "yichen.inspiration_generator",
                    policy: ResourceUseInstancePolicy::AlwaysCreate,
                    requested_instance_id: None,
                    reservation_owner: &owner,
                    trace: &trace,
                })
                .expect("instance should fit within component capacity");
            assert!(created);
            destroy_component_instance(&components, person_id, workspace_id, &instance_id, &owner)
                .expect("destroy instance");
            destroyed_instance_ids.push(instance_id);
        }

        let (instance_id, created) = resolve_component_instance(ResolveComponentInstanceInput {
            components: &components,
            person_id,
            workspace_id,
            component_id: "yichen.inspiration_generator",
            policy: ResourceUseInstancePolicy::AlwaysCreate,
            requested_instance_id: None,
            reservation_owner: "resource-use-after-destroy",
            trace: &trace,
        })
        .expect("destroyed instances should release component capacity");

        assert!(created);
        assert!(!destroyed_instance_ids.contains(&instance_id));
    }

    #[test]
    fn capacity_failure_response_carries_the_component_limit() {
        let request = CommandEnvelope::new(
            trace(),
            "capacity-response",
            RESOURCE_MANAGER_USE_PREPARE_COMMAND,
            request(
                ResourceUseTarget::External {
                    module_id: "yichen.netmusic".to_owned(),
                    module_resource_id: 1,
                },
                "capacity-response",
            ),
        )
        .expect("prepare envelope");

        let response: CommandResponseEnvelope<ResourceUseSnapshot> = failed_response_with_capacity(
            request,
            "component.instance_create_capacity_reached",
            Some(4),
        )
        .expect("structured capacity response");
        let CommandOutcome::Failed { error } = response.outcome else {
            panic!("capacity response should fail")
        };

        assert_eq!(error.code, "component.instance_create_capacity_reached");
        assert_eq!(
            error.message_key,
            "error.component.instance_create_capacity_reached"
        );
        assert_eq!(
            error.safe_params.get("max_instances"),
            Some(&SafeValue::Integer(4))
        );
    }

    #[test]
    fn external_prepare_failure_preserves_bounded_cause_for_response_and_ledger() {
        let command_request = CommandEnvelope::new(
            trace(),
            "external-cause-response",
            RESOURCE_MANAGER_USE_PREPARE_COMMAND,
            request(
                ResourceUseTarget::External {
                    module_id: "yichen.netmusic".to_owned(),
                    module_resource_id: 1,
                },
                "external-cause-response",
            ),
        )
        .expect("prepare envelope");
        let failure = ResourceUsePrepareFailure::from_external(
            crate::external_platform::ExternalPlatformError::new(
                "external_platform.kugou_playback_failed",
                "provider detail must not enter the command envelope",
            )
            .with_cause_code("external_platform.kugou_playback.vip_api_rejected"),
        );

        assert_eq!(
            failure.ledger_error_code(),
            "external_platform.kugou_playback.vip_api_rejected"
        );
        let coordinator = DesktopResourceUseState::new().expect("resource use state");
        let ledger_request = request(
            ResourceUseTarget::External {
                module_id: "yichen.netmusic".to_owned(),
                module_resource_id: 1,
            },
            "external-cause-ledger",
        );
        let BeginPrepare::Reserved(use_id) = coordinator
            .begin_prepare("person-1", "workspace-1", &ledger_request, 10)
            .expect("reserve ledger entry")
        else {
            panic!("new prepare should reserve a ledger entry")
        };
        coordinator.fail_prepare(&use_id, failure.ledger_error_code(), 11);
        let ledger = coordinator
            .snapshots_for_owner("person-1", "workspace-1")
            .expect("read failure ledger");
        assert_eq!(ledger.len(), 1);
        assert_eq!(ledger[0].phase, ResourceUsePhase::Failed);
        assert_eq!(
            ledger[0].error_code.as_deref(),
            Some("external_platform.kugou_playback.vip_api_rejected")
        );
        let response: CommandResponseEnvelope<ResourceUseSnapshot> = failed_response_with_details(
            command_request,
            failure.code,
            failure.cause_code,
            failure.max_instances,
        )
        .expect("structured external failure response");
        let CommandOutcome::Failed { error } = response.outcome else {
            panic!("external prepare response should fail")
        };

        assert_eq!(error.code, "external_platform.kugou_playback_failed");
        assert_eq!(
            error.cause_code.as_deref(),
            Some("external_platform.kugou_playback.vip_api_rejected")
        );
        assert_eq!(
            error.safe_params.get("cause_code"),
            Some(&SafeValue::String(
                "external_platform.kugou_playback.vip_api_rejected".to_owned()
            ))
        );
    }

    #[test]
    fn registry_rejects_ambiguous_local_open_bindings() {
        let mut registry = ResourceUsePipelineRegistry::new().unwrap();
        assert_eq!(
            registry.register_local_binding(
                "MP4",
                ResourceUseIntent::Open,
                "resource.local.music/v1",
                "audio/mpeg",
            ),
            Err("resource.use_pipeline_registry_conflict")
        );
    }

    #[test]
    fn external_routes_are_stable_and_extensible() {
        let registry = ResourceUsePipelineRegistry::new().unwrap();
        for route in [registry.external_audio().unwrap(), registry.external_video().unwrap()] {
            assert_eq!(route.module_id, MULTIMEDIA_MODULE_ID);
            assert_eq!(route.capabilities, vec!["open", "play"]);
        }
        assert_eq!(
            registry.external_audio().unwrap().pipeline_id,
            "resource.external.audio/v1"
        );
        assert_eq!(
            registry.external_video().unwrap().pipeline_id,
            "resource.external.video/v1"
        );
        assert_eq!(
            registry.external_web().unwrap().pipeline_id,
            "resource.external.web/v1"
        );
    }

    #[test]
    fn network_lyrics_are_kept_only_when_the_component_command_can_bound_them() {
        assert_eq!(
            bounded_network_lyric(Some("[00:01.00]line".to_owned())),
            Some("[00:01.00]line".to_owned())
        );
        assert_eq!(bounded_network_lyric(Some("  ".to_owned())), None);
        assert_eq!(
            bounded_network_lyric(Some("x".repeat(NETWORK_LYRIC_COMMAND_MAX_BYTES + 1))),
            None
        );
    }

    #[test]
    fn background_cleanup_builds_a_valid_trace() {
        resource_use_cleanup_trace().expect("cleanup trace");
    }

    #[test]
    fn local_source_fence_detects_same_path_replacement_without_reading_file_contents() {
        let root = std::env::temp_dir().join(format!(
            "yichen-resource-use-fence-{}",
            random_hex(8).expect("random fixture")
        ));
        std::fs::create_dir_all(&root).expect("fixture root");
        let path = root.join("track.bin");
        std::fs::write(&path, b"first").expect("first source");
        let first = local_source_fence(&path).expect("first fence");
        std::fs::write(&path, b"replacement-content").expect("replacement source");
        let replacement = local_source_fence(&path).expect("replacement fence");
        assert_ne!(first, replacement);
        std::fs::remove_dir_all(root).expect("fixture cleanup");
    }

    #[test]
    fn duplicate_prepare_is_idempotent_and_target_is_single_flight() {
        let state = DesktopResourceUseState::new().unwrap();
        let target = ResourceUseTarget::Local {
            resource_id: 7,
            item_id: Some("video".to_owned()),
        };
        let request = request(target.clone(), "double-click-1");
        let BeginPrepare::Reserved(use_id) = state
            .begin_prepare("person", "workspace", &request, 1)
            .unwrap()
        else {
            panic!("first call must reserve");
        };
        let snapshot = terminal_unsupported_snapshot(&use_id, target).unwrap();
        state
            .finish_prepare(
                &use_id,
                snapshot.clone(),
                ResourceUseExecutionPlan::Unsupported,
                2,
            )
            .unwrap();
        let BeginPrepare::Existing(replayed) = state
            .begin_prepare("person", "workspace", &request, 3)
            .unwrap()
        else {
            panic!("duplicate must replay");
        };
        assert_eq!(replayed.use_id, snapshot.use_id);
    }

    #[test]
    fn prepared_lease_expires_once_but_committing_and_queued_work_is_never_reaped() {
        let state = DesktopResourceUseState::new().unwrap();
        let target = ResourceUseTarget::Local {
            resource_id: 71,
            item_id: Some("track".to_owned()),
        };
        let first = request(target.clone(), "lease-first");
        let BeginPrepare::Reserved(first_use_id) = state
            .begin_prepare("person", "workspace", &first, 10)
            .unwrap()
        else {
            unreachable!();
        };
        let mut first_snapshot =
            terminal_unsupported_snapshot(&first_use_id, target.clone()).unwrap();
        first_snapshot.phase = ResourceUsePhase::Prepared;
        state
            .finish_prepare(
                &first_use_id,
                first_snapshot,
                ResourceUseExecutionPlan::Unsupported,
                11,
            )
            .unwrap();

        let expired_at = 10 + RESOURCE_USE_PREPARE_LEASE_MS;
        let claimed = state.claim_expired(expired_at).unwrap();
        assert_eq!(claimed.len(), 1);
        state.finish_expired_cleanup(&claimed[0], Ok(())).unwrap();
        assert_eq!(
            state
                .operation_for_owner("person", "workspace", &first_use_id)
                .unwrap()
                .snapshot
                .phase,
            ResourceUsePhase::Cancelled
        );

        let second = request(target, "lease-second");
        let BeginPrepare::Reserved(second_use_id) = state
            .begin_prepare("person", "workspace", &second, expired_at + 1)
            .unwrap()
        else {
            panic!("expired reservation must release its target")
        };
        let mut second_snapshot =
            terminal_unsupported_snapshot(&second_use_id, second.target.clone()).unwrap();
        second_snapshot.phase = ResourceUsePhase::Prepared;
        state
            .finish_prepare(
                &second_use_id,
                second_snapshot,
                ResourceUseExecutionPlan::Unsupported,
                expired_at + 2,
            )
            .unwrap();
        state
            .begin_commit("person", "workspace", &second_use_id, expired_at + 3)
            .unwrap();
        assert!(
            state
                .claim_expired(expired_at + RESOURCE_USE_PREPARE_LEASE_MS + 10)
                .unwrap()
                .is_empty(),
            "commit ownership must permanently leave the five-minute lease domain"
        );
        state
            .finish_commit(
                &second_use_id,
                ResourceUsePhase::Queued,
                Some("command-1".to_owned()),
                None,
                expired_at + 4,
            )
            .unwrap();
        assert!(
            state
                .claim_expired(expired_at + RESOURCE_USE_PREPARE_LEASE_MS + 20)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_prepare_finishing_after_its_fixed_deadline_cannot_rebind_the_target() {
        let state = DesktopResourceUseState::new().unwrap();
        let target = ResourceUseTarget::Local {
            resource_id: 72,
            item_id: None,
        };
        let first = request(target.clone(), "late-first");
        let BeginPrepare::Reserved(use_id) = state
            .begin_prepare("person", "workspace", &first, 100)
            .unwrap()
        else {
            unreachable!();
        };
        let expired_at = 100 + RESOURCE_USE_PREPARE_LEASE_MS;
        assert!(state.claim_expired(expired_at).unwrap().is_empty());
        let BeginPrepare::Reserved(new_use_id) = state
            .begin_prepare(
                "person",
                "workspace",
                &request(target.clone(), "late-second"),
                expired_at,
            )
            .expect("expired preparing operation must release the target immediately")
        else {
            unreachable!();
        };
        let mut snapshot = terminal_unsupported_snapshot(&use_id, target.clone()).unwrap();
        snapshot.phase = ResourceUsePhase::Prepared;
        assert_eq!(
            state.finish_prepare(
                &use_id,
                snapshot,
                ResourceUseExecutionPlan::Unsupported,
                expired_at + 1,
            ),
            Err("resource.use_prepare_expired")
        );
        assert!(matches!(
            state.begin_prepare(
                "person",
                "workspace",
                &request(target, "late-third"),
                expired_at + 2,
            ),
            Err("resource.use_target_busy")
        ));
        assert!(
            state
                .shared
                .lock()
                .expect("state")
                .operations
                .contains_key(&new_use_id)
        );
    }

    #[test]
    fn identity_clear_drops_old_idempotency_and_target_locks() {
        let state = DesktopResourceUseState::new().unwrap();
        let target = ResourceUseTarget::Local {
            resource_id: 73,
            item_id: None,
        };
        let first = request(target.clone(), "logout-key");
        let BeginPrepare::Reserved(use_id) = state
            .begin_prepare("person", "workspace", &first, 1)
            .unwrap()
        else {
            unreachable!();
        };
        let mut snapshot = terminal_unsupported_snapshot(&use_id, target.clone()).unwrap();
        snapshot.phase = ResourceUsePhase::Prepared;
        state
            .finish_prepare(&use_id, snapshot, ResourceUseExecutionPlan::Unsupported, 2)
            .unwrap();
        let old_epoch = state
            .operation_for_owner("person", "workspace", &use_id)
            .unwrap()
            .identity_epoch;

        {
            let _transition = state.identity_transition.write().unwrap();
            state.identity_epoch.fetch_add(1, Ordering::AcqRel);
            assert_eq!(state.drain_person("person").unwrap().len(), 1);
        }
        let BeginPrepare::Reserved(new_use_id) = state
            .begin_prepare("person", "workspace", &first, 3)
            .expect("same person may start a new-session use")
        else {
            unreachable!()
        };
        let new_epoch = state
            .shared
            .lock()
            .unwrap()
            .operations
            .get(&new_use_id)
            .unwrap()
            .identity_epoch;
        assert_ne!(old_epoch, new_epoch, "logout must fence the old session");
    }

    #[test]
    fn identity_cleanup_retains_failed_plan_until_retry_without_touching_new_use() {
        let state = DesktopResourceUseState::new().unwrap();
        let target = ResourceUseTarget::Local {
            resource_id: 74,
            item_id: None,
        };
        let prepare = request(target.clone(), "cleanup-retry");
        let BeginPrepare::Reserved(old_id) = state
            .begin_prepare("person", "workspace", &prepare, 1)
            .unwrap()
        else {
            unreachable!()
        };
        let mut snapshot = terminal_unsupported_snapshot(&old_id, target).unwrap();
        snapshot.phase = ResourceUsePhase::Prepared;
        state
            .finish_prepare(&old_id, snapshot, ResourceUseExecutionPlan::Unsupported, 2)
            .unwrap();

        let claimed = state.drain_person("person").unwrap();
        assert_eq!(claimed.len(), 1);
        assert!(
            state.drain_person("person").unwrap().is_empty(),
            "no duplicate cleanup owner"
        );
        assert_eq!(
            state.finish_expired_cleanup(&claimed[0], Err("synthetic.close_failed")),
            Err("synthetic.close_failed")
        );
        let retry_at = {
            let inner = state.shared.lock().unwrap();
            let pending = inner.operations.get(&old_id).unwrap();
            assert!(pending.plan.is_some());
            assert!(!pending.cancelling);
            pending.cleanup_retry_at_unix_ms
        };
        let BeginPrepare::Reserved(new_id) = state
            .begin_prepare("person", "workspace", &prepare, retry_at)
            .unwrap()
        else {
            unreachable!()
        };
        assert_ne!(old_id, new_id);
        assert!(state.claim_expired(retry_at - 1).unwrap().is_empty());
        let retry = state.claim_expired(retry_at).unwrap();
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0].snapshot.use_id, old_id);
        state.finish_expired_cleanup(&retry[0], Ok(())).unwrap();
        let inner = state.shared.lock().unwrap();
        assert!(inner.operations.get(&old_id).unwrap().plan.is_none());
        assert!(inner.operations.contains_key(&new_id));
        assert!(inner.active_targets.values().any(|id| id == &new_id));
    }

    #[test]
    fn wrong_owner_cannot_read_or_transition() {
        let state = DesktopResourceUseState::new().unwrap();
        let request = request(
            ResourceUseTarget::External {
                module_id: "bilibili".to_owned(),
                module_resource_id: 9,
            },
            "open-9",
        );
        let BeginPrepare::Reserved(use_id) = state
            .begin_prepare("person", "workspace", &request, 1)
            .unwrap()
        else {
            unreachable!();
        };
        let snapshot = terminal_unsupported_snapshot(&use_id, request.target).unwrap();
        state
            .finish_prepare(&use_id, snapshot, ResourceUseExecutionPlan::Unsupported, 2)
            .unwrap();
        assert!(
            state
                .operation_for_owner("other", "workspace", &use_id)
                .is_err()
        );
    }

    #[test]
    fn projection_cancel_is_idempotent_and_releases_single_flight() {
        let state = DesktopResourceUseState::new().unwrap();
        let target = ResourceUseTarget::Local {
            resource_id: 3,
            item_id: Some("text".to_owned()),
        };
        let first = request(target.clone(), "open-text-1");
        let BeginPrepare::Reserved(use_id) = state
            .begin_prepare("person", "workspace", &first, 1)
            .unwrap()
        else {
            unreachable!();
        };
        let mut snapshot = terminal_unsupported_snapshot(&use_id, target.clone()).unwrap();
        snapshot.phase = ResourceUsePhase::Prepared;
        snapshot.route = ResourceUseRoute::Component;
        state
            .finish_prepare(&use_id, snapshot, ResourceUseExecutionPlan::Unsupported, 2)
            .unwrap();
        assert!(
            state
                .cancel_with_cleanup("person", "workspace", &use_id, 3, |_| Ok(()))
                .unwrap()
                .cancelled
        );
        assert!(
            !state
                .cancel_with_cleanup("person", "workspace", &use_id, 4, |_| Ok(()))
                .unwrap()
                .cancelled
        );
        assert!(matches!(
            state.begin_prepare("person", "workspace", &request(target, "open-text-2"), 5),
            Ok(BeginPrepare::Reserved(_))
        ));
    }

    #[test]
    fn cancellation_owns_cleanup_and_reserves_target_until_cleanup_finishes() {
        let state = DesktopResourceUseState::new().unwrap();
        let target = ResourceUseTarget::Local {
            resource_id: 31,
            item_id: None,
        };
        let BeginPrepare::Reserved(use_id) = state
            .begin_prepare(
                "person",
                "workspace",
                &request(target.clone(), "cancel-first"),
                1,
            )
            .unwrap()
        else {
            unreachable!()
        };
        let mut snapshot = terminal_unsupported_snapshot(&use_id, target.clone()).unwrap();
        snapshot.phase = ResourceUsePhase::Prepared;
        state
            .finish_prepare(&use_id, snapshot, ResourceUseExecutionPlan::Unsupported, 2)
            .unwrap();
        state
            .cancel_with_cleanup("person", "workspace", &use_id, 3, |_| {
                assert_eq!(
                    state
                        .begin_commit("person", "workspace", &use_id, 4)
                        .unwrap_err(),
                    "resource.use_not_committable"
                );
                assert!(matches!(
                    state.begin_prepare(
                        "person",
                        "workspace",
                        &request(target.clone(), "cancel-second"),
                        4
                    ),
                    Err("resource.use_target_busy")
                ));
                assert_eq!(
                    state
                        .cancel_with_cleanup("person", "workspace", &use_id, 4, |_| {
                            panic!("duplicate cancellation must not clean twice")
                        })
                        .unwrap_err(),
                    "resource.use_cancel_in_progress"
                );
                Ok(())
            })
            .unwrap();
        assert!(matches!(
            state.begin_prepare("person", "workspace", &request(target, "cancel-second"), 5),
            Ok(BeginPrepare::Reserved(_))
        ));
    }

    #[test]
    fn preparing_or_missing_plan_never_enters_committing_and_commit_winner_cannot_be_cleaned() {
        let state = DesktopResourceUseState::new().unwrap();
        let target = ResourceUseTarget::Local {
            resource_id: 32,
            item_id: None,
        };
        let BeginPrepare::Reserved(use_id) = state
            .begin_prepare(
                "person",
                "workspace",
                &request(target.clone(), "commit-first"),
                1,
            )
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(
            state
                .begin_commit("person", "workspace", &use_id, 2)
                .unwrap_err(),
            "resource.use_prepare_in_progress"
        );
        state
            .shared
            .lock()
            .unwrap()
            .operations
            .get_mut(&use_id)
            .unwrap()
            .preparing = false;
        assert_eq!(
            state
                .begin_commit("person", "workspace", &use_id, 2)
                .unwrap_err(),
            "resource.use_plan_unavailable"
        );
        assert_eq!(
            state
                .operation_for_owner("person", "workspace", &use_id)
                .unwrap()
                .snapshot
                .phase,
            ResourceUsePhase::Prepared
        );
        let mut snapshot = terminal_unsupported_snapshot(&use_id, target.clone()).unwrap();
        snapshot.phase = ResourceUsePhase::Prepared;
        state
            .finish_prepare(&use_id, snapshot, ResourceUseExecutionPlan::Unsupported, 3)
            .unwrap();
        state
            .begin_commit("person", "workspace", &use_id, 4)
            .unwrap();
        assert_eq!(
            state
                .cancel_with_cleanup("person", "workspace", &use_id, 5, |_| {
                    panic!("commit owns the plan")
                })
                .unwrap_err(),
            "resource.use_commit_in_progress"
        );
        state.finish_failed_commit_cleanup(&use_id, "component.instance_not_found", Ok(()), 6);
        assert_eq!(
            state
                .operation_for_owner("person", "workspace", &use_id)
                .unwrap()
                .snapshot
                .phase,
            ResourceUsePhase::Failed
        );
        assert!(matches!(
            state.begin_prepare("person", "workspace", &request(target, "commit-second"), 7),
            Ok(BeginPrepare::Reserved(_))
        ));
    }

    #[test]
    fn cancellation_cleanup_failure_retains_plan_for_exclusive_retry() {
        let state = DesktopResourceUseState::new().unwrap();
        let target = ResourceUseTarget::Local {
            resource_id: 33,
            item_id: None,
        };
        let BeginPrepare::Reserved(use_id) = state
            .begin_prepare(
                "person",
                "workspace",
                &request(target.clone(), "cleanup-failure"),
                1,
            )
            .unwrap()
        else {
            unreachable!()
        };
        let mut snapshot = terminal_unsupported_snapshot(&use_id, target.clone()).unwrap();
        snapshot.phase = ResourceUsePhase::Prepared;
        state
            .finish_prepare(&use_id, snapshot, ResourceUseExecutionPlan::Unsupported, 2)
            .unwrap();
        assert_eq!(
            state
                .cancel_with_cleanup("person", "workspace", &use_id, 3, |_| {
                    Err("resource.use_cleanup_failed")
                })
                .unwrap_err(),
            "resource.use_cleanup_failed"
        );
        let operation = state
            .operation_for_owner("person", "workspace", &use_id)
            .unwrap();
        assert_eq!(operation.snapshot.phase, ResourceUsePhase::Cancelled);
        assert_eq!(
            operation.snapshot.error_code.as_deref(),
            Some("resource.use_cleanup_failed")
        );
        assert!(operation.plan.is_some());
        assert!(!operation.cancelling);
        assert_eq!(
            operation.cleanup_retry_at_unix_ms,
            3 + RESOURCE_USE_CLEANUP_RETRY_MS
        );
        assert!(
            state
                .claim_expired(3 + RESOURCE_USE_CLEANUP_RETRY_MS - 1)
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            state.begin_prepare(
                "person",
                "workspace",
                &request(target.clone(), "cleanup-retry"),
                4
            ),
            Err("resource.use_target_busy")
        ));
        assert_eq!(
            state
                .begin_commit("person", "workspace", &use_id, 5)
                .unwrap_err(),
            "resource.use_not_committable"
        );
        let retry = state
            .cancel_with_cleanup("person", "workspace", &use_id, 6, |operation| {
                assert!(operation.plan.is_some());
                Ok(())
            })
            .unwrap();
        assert!(retry.cancelled);
        assert!(retry.snapshot.error_code.is_none());
        assert!(
            state
                .operation_for_owner("person", "workspace", &use_id)
                .unwrap()
                .plan
                .is_none()
        );
        assert!(matches!(
            state.begin_prepare("person", "workspace", &request(target, "cleanup-retry"), 7),
            Ok(BeginPrepare::Reserved(_))
        ));
    }

    #[test]
    fn failed_commit_cleanup_is_retried_without_exposing_the_target() {
        let state = DesktopResourceUseState::new().unwrap();
        let target = ResourceUseTarget::Local {
            resource_id: 34,
            item_id: None,
        };
        let BeginPrepare::Reserved(use_id) = state
            .begin_prepare(
                "person",
                "workspace",
                &request(target.clone(), "commit-cleanup-failure"),
                1,
            )
            .unwrap()
        else {
            unreachable!()
        };
        let mut snapshot = terminal_unsupported_snapshot(&use_id, target.clone()).unwrap();
        snapshot.phase = ResourceUsePhase::Prepared;
        state
            .finish_prepare(&use_id, snapshot, ResourceUseExecutionPlan::Unsupported, 2)
            .unwrap();
        state
            .begin_commit("person", "workspace", &use_id, 3)
            .unwrap();
        state.finish_failed_commit_cleanup(
            &use_id,
            "component.instance_command_revision_busy",
            Err("component.instance_destroy_cleanup_failed"),
            4,
        );
        let operation = state
            .operation_for_owner("person", "workspace", &use_id)
            .unwrap();
        assert_eq!(operation.snapshot.phase, ResourceUsePhase::Cancelled);
        assert_eq!(
            operation.snapshot.error_code.as_deref(),
            Some("component.instance_command_revision_busy")
        );
        assert!(operation.plan.is_some());
        assert!(matches!(
            state.begin_prepare(
                "person",
                "workspace",
                &request(target.clone(), "blocked-during-cleanup"),
                5,
            ),
            Err("resource.use_target_busy")
        ));
        assert!(
            state
                .claim_expired(4 + RESOURCE_USE_CLEANUP_RETRY_MS - 1)
                .unwrap()
                .is_empty()
        );
        let claimed = state
            .claim_expired(4 + RESOURCE_USE_CLEANUP_RETRY_MS)
            .unwrap();
        assert_eq!(claimed.len(), 1);
        state.finish_expired_cleanup(&claimed[0], Ok(())).unwrap();
        assert!(
            state
                .operation_for_owner("person", "workspace", &use_id)
                .unwrap()
                .plan
                .is_none()
        );
        assert!(matches!(
            state.begin_prepare(
                "person",
                "workspace",
                &request(target, "after-cleanup"),
                4 + RESOURCE_USE_CLEANUP_RETRY_MS + 1,
            ),
            Ok(BeginPrepare::Reserved(_))
        ));
    }

    #[test]
    fn control_revision_wait_retries_only_the_not_ready_state() {
        tauri::async_runtime::block_on(async {
            let mut attempts = 0;
            let result = wait_for_use_control_revision(|| {
                attempts += 1;
                Err("component.instance_not_found")
            })
            .await;
            assert_eq!(result, Err("component.instance_not_found"));
            assert_eq!(attempts, 1);
            let mut attempts = 0;
            let result = wait_for_use_control_revision(|| {
                attempts += 1;
                if attempts == 1 {
                    Err("component.instance_command_control_revision_unavailable")
                } else {
                    Ok(7)
                }
            })
            .await;
            assert_eq!(result, Ok(7));
            assert_eq!(attempts, 2);
        });
    }

    #[test]
    fn queued_dispatch_releases_target_lock_but_is_not_cancellable() {
        let state = DesktopResourceUseState::new().unwrap();
        let target = ResourceUseTarget::Local {
            resource_id: 4,
            item_id: Some("video".to_owned()),
        };
        let first = request(target.clone(), "open-video-1");
        let BeginPrepare::Reserved(use_id) = state
            .begin_prepare("person", "workspace", &first, 1)
            .unwrap()
        else {
            unreachable!();
        };
        let mut snapshot = terminal_unsupported_snapshot(&use_id, target.clone()).unwrap();
        snapshot.phase = ResourceUsePhase::Prepared;
        snapshot.route = ResourceUseRoute::Component;
        state
            .finish_prepare(&use_id, snapshot, ResourceUseExecutionPlan::Unsupported, 2)
            .unwrap();
        state
            .begin_commit("person", "workspace", &use_id, 3)
            .unwrap();
        state
            .finish_commit(
                &use_id,
                ResourceUsePhase::Queued,
                Some("command-1".to_owned()),
                None,
                4,
            )
            .unwrap();
        assert!(matches!(
            state.begin_prepare("person", "workspace", &request(target, "open-video-2"), 5),
            Ok(BeginPrepare::Reserved(_))
        ));
        assert_eq!(
            state
                .cancel_with_cleanup("person", "workspace", &use_id, 6, |_| Ok(()))
                .unwrap_err(),
            "resource.use_already_committed"
        );
    }

    #[test]
    fn agent_snapshots_are_owner_scoped_recent_bounded_and_keep_errors() {
        let state = DesktopResourceUseState::new().unwrap();
        for resource_id in 1..=52_u64 {
            let target = ResourceUseTarget::Local {
                resource_id,
                item_id: None,
            };
            let current = request(target.clone(), &format!("owner-open-{resource_id}"));
            let BeginPrepare::Reserved(use_id) = state
                .begin_prepare("person", "workspace", &current, resource_id)
                .unwrap()
            else {
                unreachable!();
            };
            let snapshot = terminal_unsupported_snapshot(&use_id, target).unwrap();
            state
                .finish_prepare(
                    &use_id,
                    snapshot,
                    ResourceUseExecutionPlan::Unsupported,
                    resource_id,
                )
                .unwrap();
        }

        let other_target = ResourceUseTarget::Local {
            resource_id: 999,
            item_id: None,
        };
        let other_request = request(other_target.clone(), "other-open");
        let BeginPrepare::Reserved(other_use_id) = state
            .begin_prepare("other", "workspace", &other_request, 999)
            .unwrap()
        else {
            unreachable!();
        };
        state
            .finish_prepare(
                &other_use_id,
                terminal_unsupported_snapshot(&other_use_id, other_target).unwrap(),
                ResourceUseExecutionPlan::Unsupported,
                999,
            )
            .unwrap();

        let snapshots = state.snapshots_for_owner("person", "workspace").unwrap();
        assert_eq!(snapshots.len(), RESOURCE_USE_AGENT_LIST_MAX_OPERATIONS);
        assert_eq!(snapshots.first().unwrap().updated_at_unix_ms, 52);
        assert_eq!(snapshots.last().unwrap().updated_at_unix_ms, 3);
        assert!(
            snapshots
                .windows(2)
                .all(|pair| { pair[0].updated_at_unix_ms >= pair[1].updated_at_unix_ms })
        );
        assert!(snapshots.iter().all(|snapshot| {
            snapshot.error_code.as_deref() == Some("resource.use_format_unsupported")
                && snapshot.updated_at_unix_ms != 999
        }));
    }

    #[test]
    fn ledger_is_bounded_and_keeps_indexes_in_sync() {
        let state = DesktopResourceUseState::new().unwrap();
        let pending_target = ResourceUseTarget::Local {
            resource_id: 9000,
            item_id: None,
        };
        let BeginPrepare::Reserved(pending_id) = state
            .begin_prepare(
                "person",
                "workspace",
                &request(pending_target.clone(), "pending-cleanup"),
                1,
            )
            .unwrap()
        else {
            unreachable!()
        };
        let mut pending = terminal_unsupported_snapshot(&pending_id, pending_target).unwrap();
        pending.phase = ResourceUsePhase::Prepared;
        state
            .finish_prepare(
                &pending_id,
                pending,
                ResourceUseExecutionPlan::Unsupported,
                2,
            )
            .unwrap();
        assert_eq!(state.drain_person("person").unwrap().len(), 1);
        for resource_id in 1..=(RESOURCE_USE_LEDGER_MAX_OPERATIONS as u64 + 8) {
            let target = ResourceUseTarget::Local {
                resource_id,
                item_id: None,
            };
            let current = request(target.clone(), &format!("open-{resource_id}"));
            let BeginPrepare::Reserved(use_id) = state
                .begin_prepare("person", "workspace", &current, resource_id)
                .unwrap()
            else {
                unreachable!();
            };
            let snapshot = terminal_unsupported_snapshot(&use_id, target).unwrap();
            state
                .finish_prepare(
                    &use_id,
                    snapshot,
                    ResourceUseExecutionPlan::Unsupported,
                    resource_id,
                )
                .unwrap();
        }
        let ledger = state.shared.lock().unwrap();
        assert!(ledger.operations.len() <= RESOURCE_USE_LEDGER_MAX_OPERATIONS);
        assert!(ledger.idempotency.len() <= ledger.operations.len());
        let pending = ledger
            .operations
            .get(&pending_id)
            .expect("in-flight cleanup cannot be pruned");
        assert!(pending.cancelling && pending.plan.is_some());
    }
}
