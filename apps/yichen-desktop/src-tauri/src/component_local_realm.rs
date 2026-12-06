//! Local installed code runs once per native instance, never once per display.
//! Main-window messages are a finite bridge to the original scoped tool adapters.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, Runtime, State, Webview};
use yichen_component_realm::{RealmAsset, RealmAssets};
use yichen_components::VerifiedComponentRuntimePackage;
use yichen_contracts::{
    BrowserSurfaceBounds, BrowserSurfaceRegion, ComponentRenderTarget, ComponentRuntimeAssetRole,
    ComponentToolRequirement, ComponentViewBinding,
};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::component_host::DesktopComponentState;
use crate::component_local_activation::derive_local_tool_support;
use crate::component_local_profile_cache::ProfileCache;
use crate::component_source_snapshot::{
    ComponentInstanceSourceBinding, ComponentInstanceSourceDescriptor,
};
use crate::desktop_instance::DesktopDataRootWriterLease;
use crate::ipc_caller::is_main_renderer;

const INVALID: &str = "component.local_bundle.request_invalid";
const UNAVAILABLE: &str = "component.local_bundle.host_unavailable";
const STALE: &str = "component.local_bundle.source_retired";
const MAX_ATTACHMENTS: usize = 32;
const MAX_PENDING: usize = 8;
const MAX_SAFE_REVISION: u64 = 9_007_199_254_740_991;
const MAX_MESSAGE_BYTES: usize = 262_144;
const SURFACE_EVENT: &str = "component-local-surface-state";
const RPC_EVENT: &str = "component-local-realm-rpc";
const RETIRED_EVENT: &str = "component-local-realm-retired";

#[derive(Clone)]
pub(crate) struct DesktopComponentLocalRealmState {
    inner: Arc<RealmHost>,
}

struct RealmHost {
    profiles: Arc<ProfileCache>,
    records: Mutex<BTreeMap<String, Arc<InstanceRealm>>>,
}

struct InstanceRealm {
    scope: AuthenticatedInterconnectScope,
    source: Arc<ComponentInstanceSourceBinding>,
    runtime: LocalRuntimeDescriptor,
    port_id: String,
    retired: AtomicBool,
    state: Mutex<InstancePresentation>,
}

#[derive(Clone, Serialize)]
pub(crate) struct LocalRuntimeDescriptor {
    pub(crate) source: ComponentInstanceSourceDescriptor,
    pub(crate) tool_requirements: Vec<ComponentToolRequirement>,
}

#[derive(Serialize)]
struct LocalRuntimeRpcDescriptor<'a> {
    #[serde(flatten)]
    runtime: &'a LocalRuntimeDescriptor,
    media_protocol_available: bool,
}

struct InstancePresentation {
    attachments: AttachmentSet,
    native_state: &'static str,
    media_protocol_available: bool,
    entry_ready: bool,
    pending: BTreeSet<String>,
    last_request: u64,
}

#[derive(Default)]
struct AttachmentSet {
    revision: u64,
    entries: BTreeMap<String, Attachment>,
}

#[derive(Clone)]
struct Attachment {
    binding: ComponentViewBinding,
    surface_ref: String,
    session: String,
    renderer_id: String,
    admitted_revision: u64,
    bounds: BrowserSurfaceBounds,
    regions: Vec<BrowserSurfaceRegion>,
    visible: bool,
    mounted: bool,
}

#[derive(Clone, Serialize)]
pub(crate) struct LocalSurfaceState {
    surface_ref: String,
    surface_session_id: String,
    source_generation: u64,
    native_state: &'static str,
    renderer_mounted: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalSurfaceOpen {
    binding_id: String,
    expected_binding_revision: u64,
    surface_session_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalSurfaceLayout {
    surface_ref: String,
    surface_session_id: String,
    bounds: BrowserSurfaceBounds,
    visible_regions: Vec<BrowserSurfaceRegion>,
    visible: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalRealmReply {
    runtime_ref: String,
    request_id: String,
    ok: bool,
    value: Option<Value>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthorRequest {
    request_id: String,
    method: String,
    args: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MountedAck {
    surface_ref: String,
    surface_session_id: String,
    binding_revision: u64,
    attachment_revision: u64,
}

impl DesktopComponentLocalRealmState {
    pub(crate) fn new(
        _writer: &DesktopDataRootWriterLease,
        profiles: PathBuf,
    ) -> Result<Self, &'static str> {
        if !profiles.is_absolute() {
            return Err(INVALID);
        }
        Ok(Self {
            inner: Arc::new(RealmHost {
                profiles: Arc::new(ProfileCache::open(profiles).map_err(|_| INVALID)?),
                records: Mutex::new(BTreeMap::new()),
            }),
        })
    }

    fn record(&self, reference: &str) -> Result<Arc<InstanceRealm>, &'static str> {
        self.inner
            .records
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .get(reference)
            .cloned()
            .ok_or(STALE)
    }

    fn surface(&self, surface: &str, session: &str) -> Result<Arc<InstanceRealm>, &'static str> {
        // Never wait for presentation state while holding the host map: native
        // presentation may enter the component/identity boundary in turn.
        let records = snapshot_owned_records(&self.inner.records)?;
        for record in records {
            let state = record.state.lock().map_err(|_| UNAVAILABLE)?;
            if state
                .attachments
                .entries
                .get(surface)
                .is_some_and(|entry| entry.session == session)
            {
                return Ok(Arc::clone(&record));
            }
        }
        Err("component.local_bundle.attachment_stale")
    }

    /// Logout/source teardown revokes only this process's display authority.
    /// It never settles a Task, writes an ACK, or removes saved component data.
    pub(crate) fn retire_person(
        &self,
        app: &AppHandle,
        person_id: &str,
    ) -> Result<(), &'static str> {
        let records = drain_owned_records(
            &mut *self.inner.records.lock().map_err(|_| UNAVAILABLE)?,
            |record| record.runtime.source.person_id == person_id,
        );
        for record in records {
            retire_record(app, &record, "component.local_bundle.identity_changed");
        }
        Ok(())
    }

    pub(crate) fn retire_instance(
        &self,
        app: &AppHandle,
        person: &str,
        workspace: &str,
        instance: &str,
    ) -> Result<(), &'static str> {
        let records = drain_owned_records(
            &mut *self.inner.records.lock().map_err(|_| UNAVAILABLE)?,
            |record| {
                let source = &record.runtime.source;
                source.person_id == person
                    && source.workspace_id == workspace
                    && source.instance_id == instance
            },
        );
        for record in records {
            retire_record(app, &record, "component.local_bundle.instance_retired");
        }
        Ok(())
    }
}

fn drain_owned_records<T>(
    records: &mut BTreeMap<String, Arc<T>>,
    matches_owner: impl Fn(&T) -> bool,
) -> Vec<Arc<T>> {
    let keys = records
        .iter()
        .filter(|(_, record)| matches_owner(record))
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();
    keys.into_iter()
        .filter_map(|key| records.remove(&key))
        .collect()
}

fn snapshot_owned_records<T>(
    records: &Mutex<BTreeMap<String, Arc<T>>>,
) -> Result<Vec<Arc<T>>, &'static str> {
    Ok(records
        .lock()
        .map_err(|_| UNAVAILABLE)?
        .values()
        .cloned()
        .collect())
}

impl InstanceRealm {
    fn current(&self, app: &AppHandle) -> Result<(), &'static str> {
        if self.retired.load(Ordering::Acquire) {
            return Err(STALE);
        }
        app.state::<DesktopIdentityState>()
            .with_current_interconnect_scope(&self.scope, |_| Ok(()))
            .map_err(|_| STALE)?;
        let source = app
            .state::<DesktopComponentState>()
            .capture_instance_source(
                &self.runtime.source.person_id,
                &self.runtime.source.workspace_id,
                &self.runtime.source.instance_id,
            )?
            .ok_or(STALE)?;
        if !Arc::ptr_eq(&source, &self.source) {
            return Err(STALE);
        }
        Ok(())
    }

    fn surface_state(
        &self,
        state: &InstancePresentation,
        attachment: &Attachment,
    ) -> LocalSurfaceState {
        LocalSurfaceState {
            surface_ref: attachment.surface_ref.clone(),
            surface_session_id: attachment.session.clone(),
            source_generation: self.runtime.source.source_generation,
            native_state: state.native_state,
            renderer_mounted: attachment.mounted && state.native_state == "ready",
        }
    }

    fn emit_surfaces(&self, app: &AppHandle) {
        if let Ok(state) = self.state.lock() {
            for attachment in state.attachments.entries.values() {
                let _ = app.emit_to(
                    "main",
                    SURFACE_EVENT,
                    self.surface_state(&state, attachment),
                );
            }
        }
    }
}

impl AttachmentSet {
    fn advance(&mut self) -> Result<u64, &'static str> {
        let next = self
            .revision
            .checked_add(1)
            .filter(|revision| *revision <= MAX_SAFE_REVISION)
            .ok_or(INVALID)?;
        self.revision = next;
        Ok(next)
    }

    fn snapshot(&self) -> Value {
        json!({"kind":"local_component_attachments", "revision": self.revision,
            "attachments": self.entries.values().map(|entry| json!({
                "surface_ref":entry.surface_ref,"surface_session_id":entry.session,
                "binding_id":entry.binding.binding_id,"binding_revision":entry.binding.revision,
                "renderer_id":entry.renderer_id,"viewport_style_id":entry.binding.viewport_style_id,
                "bounds":entry.bounds,"visible":entry.visible,
            })).collect::<Vec<_>>()})
    }

    fn acknowledge(&mut self, ack: &MountedAck) -> Result<(), &'static str> {
        let entry = self.entries.get_mut(&ack.surface_ref).ok_or(INVALID)?;
        if entry.session != ack.surface_session_id
            || entry.binding.revision != ack.binding_revision
            || ack.attachment_revision < entry.admitted_revision
            || ack.attachment_revision > self.revision
        {
            return Err("component.local_bundle.attachment_stale");
        }
        entry.mounted = true;
        Ok(())
    }
}

/// This preflight verifies only byte closure and the supported single-runtime
/// shape. Real host/provider admission and per-controller isolation remain required.
pub(crate) fn prepare_realm_assets(
    package: &VerifiedComponentRuntimePackage,
) -> Result<RealmAssets, &'static str> {
    let (script, style) = shared_renderer_paths(&package.descriptor().renderers)?;
    let mut media = BTreeMap::new();
    for declaration in &package.descriptor().assets {
        if declaration.role != ComponentRuntimeAssetRole::Image {
            continue;
        }
        let asset = RealmAsset::image(
            &declaration.mime,
            Arc::clone(package.asset(&declaration.path).ok_or(INVALID)?),
        )
        .map_err(|_| "component.local_bundle.assets_invalid")?;
        let path = format!("/{}", declaration.path);
        if media.insert(path, asset).is_some() {
            return Err(INVALID);
        }
    }
    RealmAssets::new(
        Arc::clone(package.asset(script).ok_or(INVALID)?),
        Arc::clone(package.asset(style).ok_or(INVALID)?),
        media,
    )
    .map_err(|_| "component.local_bundle.assets_invalid")
}

fn shared_renderer_paths(
    renderers: &[yichen_contracts::ComponentRuntimeRenderer],
) -> Result<(&str, &str), &'static str> {
    let first = renderers.first().ok_or(INVALID)?;
    if renderers.iter().any(|renderer| {
        renderer.script_path != first.script_path || renderer.style_path != first.style_path
    }) {
        return Err("component.local_bundle.shared_entry_required");
    }
    Ok((&first.script_path, &first.style_path))
}

// A concurrent original wins even when this caller's new preflight was busy.
fn select_prepared_realm<T>(
    existing: Option<T>,
    prepared: Result<T, &'static str>,
) -> Result<(T, bool), &'static str> {
    match existing {
        Some(record) => Ok((record, false)),
        None => prepared.map(|record| (record, true)),
    }
}

fn renderer_for_binding<'a>(
    package: &'a VerifiedComponentRuntimePackage,
    binding: &ComponentViewBinding,
) -> Result<&'a str, &'static str> {
    let ComponentRenderTarget::TrustedLocalBundle {
        bundle_id,
        export_id,
    } = &binding.render_target
    else {
        return Err(INVALID);
    };
    package
        .descriptor()
        .renderers
        .iter()
        .find(|renderer| &renderer.bundle_id == bundle_id && &renderer.export_id == export_id)
        .map(|renderer| renderer.export_id.as_str())
        .ok_or("component.local_bundle.renderer_unavailable")
}

fn valid_reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 192
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':' | b'+')
        })
}

fn require_main_renderer<R: Runtime>(caller: &Webview<R>) -> Result<(), &'static str> {
    if is_main_renderer(caller) {
        Ok(())
    } else {
        Err("component.local_bundle.local_window_required")
    }
}

impl AuthorRequest {
    fn parse(body: &str) -> Result<Self, &'static str> {
        if body.len() > MAX_MESSAGE_BYTES {
            return Err("component.local_bundle.message_too_large");
        }
        let request: Self = serde_json::from_str(body).map_err(|_| INVALID)?;
        if request.sequence().is_none()
            || !request.args.is_object()
            || !author_method(&request.method)
        {
            return Err(INVALID);
        }
        Ok(request)
    }

    fn sequence(&self) -> Option<u64> {
        let suffix = self.request_id.strip_prefix('r')?;
        if suffix.is_empty()
            || suffix.len() > 16
            || !suffix.bytes().all(|byte| byte.is_ascii_digit())
            || suffix.starts_with('0')
        {
            return None;
        }
        suffix
            .parse()
            .ok()
            .filter(|value| *value <= MAX_SAFE_REVISION)
    }
}

fn author_method(method: &str) -> bool {
    matches!(
        method,
        "localRealmReady"
            | "localAttachmentMounted"
            | "getStatus"
            | "publishStatus"
            | "getContent"
            | "publishContent"
            | "rejectContentPatch"
            | "pullCommands"
            | "acknowledgeCommand"
            | "reportDiagnostic"
            | "toolSupport"
            | "userDataList"
            | "userDataRead"
            | "userDataAtomicReplace"
            | "userDataDelete"
            | "userDataReplaceBegin"
            | "userDataReplaceChunk"
            | "userDataReplaceSeal"
            | "userDataReplaceSealed"
            | "userDataBulkRead"
            | "userDataBulkList"
            | "userDataResultRead"
            | "userDataResultRelease"
            | "annotationList"
            | "annotationUpsert"
            | "annotationDelete"
            | "taskSubmit"
            | "taskGet"
            | "taskList"
            | "taskCancel"
            | "taskTerminalReportPull"
            | "taskTerminalReportAck"
            | "taskAdmissionStatus"
            | "fileSelect"
            | "fileEnumerate"
            | "fileRead"
            | "filePrepareAsset"
            | "fileSaveBegin"
            | "fileSaveChunk"
            | "fileSaveFinish"
            | "fileRelease"
            | "fileRenew"
            | "localMediaOpen"
            | "localMediaRelease"
            | "localMediaFingerprint"
            | "canonicalFileMediaOpen"
            | "documentPath"
            | "documentLoad"
            | "documentResultRead"
            | "documentResultRelease"
            | "documentSaveBegin"
            | "documentSaveChunk"
            | "documentSaveCommit"
            | "documentSaveRelease"
            | "documentOperationBegin"
            | "documentOperationEnd"
            | "documentCollect"
            | "pdfExportBegin"
            | "pdfExportChunk"
            | "pdfExportCommit"
            | "pdfExportRelease"
            | "pdfExportResultRead"
            | "pdfExportResultRelease"
            | "pptxExportBegin"
            | "pptxExportChunk"
            | "pptxExportCommit"
            | "pptxExportRelease"
            | "pptxExportResultRead"
            | "pptxExportResultRelease"
            | "readerOpenBegin"
            | "readerOpenChunk"
            | "readerOpenCommit"
            | "readerOpenRelease"
            | "readerOpenSource"
            | "readerRead"
            | "readerSearch"
            | "readerClose"
            | "readerRender"
            | "readerOperationResult"
            | "readerOperationCancel"
            | "readerOperationRelease"
            | "readerResultRead"
            | "readerResultRelease"
            | "taskImageImport"
            | "taskImageRead"
            | "taskImageRelease"
            | "privatePrepare"
            | "privateRecoverPrepare"
            | "privateReleasePreparation"
            | "privateSubmit"
            | "privateRefresh"
            | "privateVerifySession"
            | "privateReconcile"
            | "privateReleaseUnused"
            | "privateOwnerStatus"
            | "privateOwnerTaskGet"
            | "privateOwnerReportPull"
            | "privateOwnerReportAck"
            | "privateOwnerConsume"
            | "privateOwnerFinish"
            | "privateOwnerRawRead"
            | "privateOwnerRawList"
            | "privateOwnerRawDelete"
            | "privateOwnerRawResultRead"
            | "privateOwnerRawResultRelease"
            | "privateOwnerRawWriteBegin"
            | "privateOwnerRawWriteChunk"
            | "privateOwnerRawWriteCommit"
            | "privateOwnerRawWriteRelease"
            | "resourceSaveBegin"
            | "resourceSaveChunk"
            | "resourceSaveCommit"
            | "resourceSaveRelease"
    )
}

fn retire_record(app: &AppHandle, record: &Arc<InstanceRealm>, reason: &'static str) {
    if record.retired.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Ok(mut state) = record.state.lock() {
        state.native_state = "failed";
        state.media_protocol_available = false;
        state.pending.clear();
    }
    record.emit_surfaces(app);
    let _ = app.emit_to(
        "main",
        RETIRED_EVENT,
        json!({"runtime_ref":record.runtime.source.canonical_runtime_ref,"reason":reason}),
    );
    #[cfg(windows)]
    {
        let reference = record.runtime.source.canonical_runtime_ref.clone();
        let _ = app.run_on_main_thread(move || windows::retire(&reference));
    }
}

#[cfg(windows)]
async fn prepare_profile_operation(
    app: &AppHandle,
    profiles: Arc<ProfileCache>,
    new_port: Option<String>,
) -> Result<Option<PathBuf>, &'static str> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        if let Err(upkeep) = sender.send(windows::reap_profiles()) {
            windows::abandon_profiles(upkeep.abandoned);
        }
    })
    .map_err(|_| UNAVAILABLE)?;
    let upkeep = receiver.await.map_err(|_| UNAVAILABLE)?;
    tauri::async_runtime::spawn_blocking(move || {
        for profile in upkeep.abandoned {
            profile.abandon();
        }
        for (profile, exited_at) in upkeep.releases {
            // A failed write keeps its bounded retirement entry for a later
            // normal operation. It must not turn into a fabricated release.
            if let Err(error) = profile.release(exited_at) {
                eprintln!("component profile release deferred: {error}");
            }
        }
        match crate::ipc::unix_time_ms() {
            Ok(now) => {
                if let Err(error) = profiles.maintain(now) {
                    // Old unknown/cache failures do not revoke a live component.
                    eprintln!("component profile maintenance deferred: {error}");
                }
            }
            Err(error) if new_port.is_some() => return Err(error),
            Err(error) => eprintln!("component profile maintenance deferred: {error}"),
        }
        new_port
            .map(|port| {
                profiles
                    .new_profile_path(&port)
                    .map_err(|_| "component.local_bundle.profile_unavailable")
            })
            .transpose()
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

#[tauri::command]
pub(crate) async fn component_local_surface_open(
    app: AppHandle,
    caller: Webview,
    state: State<'_, DesktopComponentLocalRealmState>,
    request: LocalSurfaceOpen,
) -> Result<LocalSurfaceState, &'static str> {
    require_main_renderer(&caller)?;
    #[cfg(windows)]
    let window = caller.window();
    if !cfg!(windows) {
        return Err("component.local_bundle.platform_unsupported");
    }
    if !valid_reference(&request.binding_id)
        || !valid_reference(&request.surface_session_id)
        || request.expected_binding_revision == 0
        || request.expected_binding_revision > MAX_SAFE_REVISION
    {
        return Err(INVALID);
    }
    let identity = app.state::<DesktopIdentityState>();
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let (binding, source) = app
        .state::<DesktopComponentState>()
        .capture_local_runtime_view(
            &scope.native.owner_person_id,
            &scope.native.personal_workspace_id,
            &request.binding_id,
            request.expected_binding_revision,
        )?;
    let package = source.version().package();
    let assets = prepare_realm_assets(package)?;
    let renderer_id = renderer_for_binding(package, &binding)?.to_owned();
    let descriptor = source.descriptor();
    if descriptor.source_generation == 0 || descriptor.source_generation > MAX_SAFE_REVISION {
        return Err(INVALID);
    }
    let surface_ref = format!("local-surface-{}", crate::ipc::random_hex(24)?);
    let existing = {
        let records = state.inner.records.lock().map_err(|_| UNAVAILABLE)?;
        records.get(&descriptor.canonical_runtime_ref).cloned()
    };
    let (record, created) = match existing {
        Some(record) => (record, false),
        None => {
            // Source/provider work must not hold the records or identity lock.
            let prepared = (|| {
                identity.check_interconnect_scope(&scope)?;
                source.require_new_admission()?;
                let approved_features = source
                    .version()
                    .granted_features()
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>();
                let support = derive_local_tool_support(
                    &app,
                    &source.pin().owner,
                    package,
                    &approved_features,
                )?;
                Ok(Arc::new(InstanceRealm {
                    scope: scope.clone(),
                    source: Arc::clone(&source),
                    runtime: LocalRuntimeDescriptor {
                        source: descriptor.clone(),
                        tool_requirements: support.tool_requirements,
                    },
                    port_id: format!("local-{}", crate::ipc::random_hex(24)?),
                    retired: AtomicBool::new(false),
                    state: Mutex::new(InstancePresentation {
                        attachments: AttachmentSet::default(),
                        native_state: "initializing",
                        media_protocol_available: false,
                        entry_ready: false,
                        pending: BTreeSet::new(),
                        last_request: 0,
                    }),
                }))
            })();
            identity.with_current_interconnect_scope(&scope, |_| {
                // Publication is bounded in-memory work only. Recheck after
                // preparation so racing displays keep one original runtime.
                let mut records = state.inner.records.lock().map_err(|_| UNAVAILABLE)?;
                let (record, created) = select_prepared_realm(
                    records.get(&descriptor.canonical_runtime_ref).cloned(),
                    prepared,
                )?;
                if created {
                    records.insert(
                        descriptor.canonical_runtime_ref.clone(),
                        Arc::clone(&record),
                    );
                }
                Ok((record, created))
            })?
        }
    };
    if !Arc::ptr_eq(&record.source, &source) {
        return Err(STALE);
    }
    record.current(&app)?;
    identity.check_interconnect_scope(&scope)?;
    let (result, attachment_changed) =
        {
            let mut current = record.state.lock().map_err(|_| UNAVAILABLE)?;
            if let Some(existing) = current.attachments.entries.values().find(|entry| {
                entry.binding == binding && entry.session == request.surface_session_id
            }) {
                (record.surface_state(&current, existing), false)
            } else {
                let replacing = current
                    .attachments
                    .entries
                    .values()
                    .any(|entry| entry.binding.binding_id == binding.binding_id);
                if current.attachments.entries.len() >= MAX_ATTACHMENTS && !replacing {
                    return Err("component.local_bundle.attachment_limit");
                }
                let admitted_revision = current.attachments.advance()?;
                current
                    .attachments
                    .entries
                    .retain(|_, entry| entry.binding.binding_id != binding.binding_id);
                let entry = Attachment {
                    binding,
                    surface_ref,
                    session: request.surface_session_id,
                    renderer_id,
                    admitted_revision,
                    bounds: BrowserSurfaceBounds {
                        x: 0,
                        y: 0,
                        width: 1,
                        height: 1,
                    },
                    regions: Vec::new(),
                    visible: false,
                    mounted: false,
                };
                let result = record.surface_state(&current, &entry);
                current
                    .attachments
                    .entries
                    .insert(entry.surface_ref.clone(), entry);
                (result, true)
            }
        };
    #[cfg(windows)]
    let profile = match prepare_profile_operation(
        &app,
        Arc::clone(&state.inner.profiles),
        created.then(|| record.port_id.clone()),
    )
    .await
    {
        Ok(profile) => profile,
        Err(error) => {
            if created {
                retire_record(&app, &record, "component.local_bundle.creation_failed");
            }
            return Err(error);
        }
    };
    #[cfg(windows)]
    if created {
        let record_copy = Arc::clone(&record);
        let app_copy = app.clone();
        let profiles = Arc::clone(&state.inner.profiles);
        let profile = profile.ok_or(UNAVAILABLE)?;
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let scheduled = app.run_on_main_thread(move || {
            let result = windows::create(
                &app_copy,
                &window,
                profile,
                Arc::clone(&profiles),
                assets,
                &record_copy,
            );
            if result.is_err() {
                retire_record(
                    &app_copy,
                    &record_copy,
                    "component.local_bundle.creation_failed",
                );
            }
            if let Err(unsent) = sender.send(result) {
                match unsent {
                    Ok(profile) => windows::abandon_profiles(vec![profile]),
                    Err(_) => {
                        let port = record_copy.port_id.clone();
                        std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
                            let _ = profiles.abandon_pending(&port);
                        }));
                    }
                }
                retire_record(
                    &app_copy,
                    &record_copy,
                    "component.local_bundle.creation_failed",
                );
                windows::retire(&record_copy.runtime.source.canonical_runtime_ref);
            }
        });
        if scheduled.is_err() {
            let _ = state.inner.profiles.abandon_pending(&record.port_id);
            retire_record(&app, &record, "component.local_bundle.creation_failed");
            return Err(UNAVAILABLE);
        }
        let created_profile = match receiver.await {
            Ok(Ok(profile)) => profile,
            Ok(Err(error)) => {
                let _ = state.inner.profiles.abandon_pending(&record.port_id);
                return Err(error);
            }
            Err(_) => {
                let _ = state.inner.profiles.abandon_pending(&record.port_id);
                retire_record(&app, &record, "component.local_bundle.creation_failed");
                return Err(UNAVAILABLE);
            }
        };
        let registered = tauri::async_runtime::spawn_blocking(move || created_profile.register())
            .await
            .map_err(|_| UNAVAILABLE)
            .and_then(|result| result);
        if let Err(error) = registered {
            retire_record(&app, &record, "component.local_bundle.creation_failed");
            return Err(error);
        }
        if let Err(error) = record.current(&app) {
            retire_record(&app, &record, STALE);
            return Err(error);
        }
    } else if attachment_changed {
        schedule_presentation(&app, &record)?;
    }
    #[cfg(not(windows))]
    let _ = (created, assets, attachment_changed);
    Ok(result)
}

#[tauri::command]
pub(crate) async fn component_local_surface_layout(
    app: AppHandle,
    caller: Webview,
    state: State<'_, DesktopComponentLocalRealmState>,
    request: LocalSurfaceLayout,
) -> Result<(), &'static str> {
    require_main_renderer(&caller)?;
    request.bounds.validate().map_err(|_| INVALID)?;
    if request.bounds.x > 32768
        || request.bounds.y > 32768
        || request.bounds.width > 32768
        || request.bounds.height > 32768
        || request.visible_regions.len() > 256
    {
        return Err(INVALID);
    }
    for region in &request.visible_regions {
        region
            .validate_within(&request.bounds)
            .map_err(|_| INVALID)?;
    }
    let record = state.surface(&request.surface_ref, &request.surface_session_id)?;
    record.current(&app)?;
    {
        let mut current = record.state.lock().map_err(|_| UNAVAILABLE)?;
        current.attachments.advance()?;
        let entry = current
            .attachments
            .entries
            .get_mut(&request.surface_ref)
            .ok_or(INVALID)?;
        entry.bounds = request.bounds;
        entry.regions = request.visible_regions;
        entry.visible = request.visible;
    }
    schedule_presentation(&app, &record)
}

#[tauri::command]
pub(crate) async fn component_local_surface_hide(
    app: AppHandle,
    caller: Webview,
    state: State<'_, DesktopComponentLocalRealmState>,
    surface_ref: String,
    surface_session_id: String,
) -> Result<(), &'static str> {
    require_main_renderer(&caller)?;
    let record = state.surface(&surface_ref, &surface_session_id)?;
    record.current(&app)?;
    {
        let mut current = record.state.lock().map_err(|_| UNAVAILABLE)?;
        current.attachments.advance()?;
        current.attachments.entries.remove(&surface_ref);
    }
    schedule_presentation(&app, &record)
}

#[tauri::command]
pub(crate) async fn component_local_surface_focus(
    app: AppHandle,
    caller: Webview,
    state: State<'_, DesktopComponentLocalRealmState>,
    surface_ref: String,
    surface_session_id: String,
) -> Result<(), &'static str> {
    require_main_renderer(&caller)?;
    let record = state.surface(&surface_ref, &surface_session_id)?;
    record.current(&app)?;
    {
        let current = record.state.lock().map_err(|_| UNAVAILABLE)?;
        let entry = current
            .attachments
            .entries
            .get(&surface_ref)
            .ok_or(INVALID)?;
        if !entry.visible || entry.regions.is_empty() || !entry.mounted {
            return Err("component.local_bundle.surface_not_ready");
        }
    }
    #[cfg(windows)]
    {
        let reference = record.runtime.source.canonical_runtime_ref.clone();
        app.run_on_main_thread(move || {
            let _ = windows::with_realm(&reference, |realm| realm.focus());
        })
        .map_err(|_| UNAVAILABLE)?;
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn component_local_realm_reply(
    app: AppHandle,
    caller: Webview,
    state: State<'_, DesktopComponentLocalRealmState>,
    request: LocalRealmReply,
) -> Result<(), &'static str> {
    require_main_renderer(&caller)?;
    let record = state.record(&request.runtime_ref)?;
    record.current(&app)?;
    if request.ok && request.error.is_some()
        || !request.ok
            && (request.value.is_some() || !request.error.as_deref().is_some_and(valid_error))
    {
        return Err(INVALID);
    }
    if !record
        .state
        .lock()
        .map_err(|_| UNAVAILABLE)?
        .pending
        .contains(&request.request_id)
    {
        return Err("component.local_bundle.reply_stale");
    }
    let payload = if request.ok {
        json!({"request_id":request.request_id,"ok":true,"value":request.value})
    } else {
        json!({"request_id":request.request_id,"ok":false,"error":request.error})
    };
    send_reply(&app, &record, &request.request_id, payload)
}

#[tauri::command]
pub(crate) async fn component_local_realm_notify(
    app: AppHandle,
    caller: Webview,
    state: State<'_, DesktopComponentLocalRealmState>,
    runtime_ref: String,
    event: Value,
) -> Result<(), &'static str> {
    require_main_renderer(&caller)?;
    let record = state.record(&runtime_ref)?;
    record.current(&app)?;
    if !matches!(
        event.get("kind").and_then(Value::as_str),
        Some("private_owner_status" | "private_task_interrupted")
    ) {
        return Err(INVALID);
    }
    post_message(&app, &record, event)
}

fn valid_error(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_')
        })
}

fn receive_author(app: &AppHandle, record: &Arc<InstanceRealm>, body: &str) {
    if record.current(app).is_err() {
        retire_record(app, record, STALE);
        return;
    }
    let Ok(request) = AuthorRequest::parse(body) else {
        return;
    };
    let admitted = (|| {
        let mut state = record.state.lock().map_err(|_| UNAVAILABLE)?;
        let sequence = request.sequence().ok_or(INVALID)?;
        if sequence <= state.last_request {
            return Err(INVALID);
        }
        state.last_request = sequence;
        if state.pending.len() >= MAX_PENDING {
            return Err("component.local_bundle.control_busy");
        }
        state.pending.insert(request.request_id.clone());
        Ok(())
    })();
    if let Err(error) = admitted {
        let _ = post_message(
            app,
            record,
            json!({"request_id":request.request_id,"ok":false,"error":error}),
        );
        return;
    }
    let result = match request.method.as_str() {
        "localRealmReady" => {
            if request.args.as_object().is_none_or(|args| !args.is_empty()) {
                Err(INVALID)
            } else {
                record
                    .state
                    .lock()
                    .map_err(|_| UNAVAILABLE)
                    .map(|mut state| {
                        state.entry_ready = true;
                    })
            }
        }
        "localAttachmentMounted" => serde_json::from_value::<MountedAck>(request.args.clone())
            .map_err(|_| INVALID)
            .and_then(|ack| {
                let binding = record
                    .state
                    .lock()
                    .map_err(|_| UNAVAILABLE)?
                    .attachments
                    .entries
                    .get(&ack.surface_ref)
                    .ok_or(INVALID)?
                    .binding
                    .clone();
                let (_, source) = app
                    .state::<DesktopComponentState>()
                    .capture_local_runtime_view(
                        &record.runtime.source.person_id,
                        &record.runtime.source.workspace_id,
                        &binding.binding_id,
                        binding.revision,
                    )?;
                if !Arc::ptr_eq(&source, &record.source) {
                    return Err(STALE);
                }
                record
                    .state
                    .lock()
                    .map_err(|_| UNAVAILABLE)?
                    .attachments
                    .acknowledge(&ack)
            }),
        _ => {
            if request.method == "reportDiagnostic"
                && request.args.get("cause").and_then(Value::as_str)
                    == Some(
                        format!(
                            "{}.renderer_mount_failed",
                            record.runtime.source.component_id
                        )
                        .as_str(),
                    )
            {
                // This is a failed presentation, not a Task/owner settlement.
                if let Ok(mut state) = record.state.lock() {
                    state.native_state = "failed";
                }
                record.emit_surfaces(app);
                let _ = schedule_presentation(app, record);
            }
            let runtime = LocalRuntimeRpcDescriptor {
                runtime: &record.runtime,
                media_protocol_available: record
                    .state
                    .lock()
                    .map(|state| state.media_protocol_available)
                    .unwrap_or(false),
            };
            if app.emit_to("main", RPC_EVENT, json!({"runtime":runtime,"request_id":request.request_id,"method":request.method,"args":request.args})).is_err() {
                let _ = send_reply(app, record, &request.request_id, json!({"request_id":request.request_id,"ok":false,"error":UNAVAILABLE}));
            }
            return;
        }
    };
    let reply = match result {
        Ok(()) => json!({"request_id":request.request_id,"ok":true,"value":null}),
        Err(error) => json!({"request_id":request.request_id,"ok":false,"error":error}),
    };
    let _ = send_reply(app, record, &request.request_id, reply);
    if request.method == "localRealmReady" {
        let _ = schedule_presentation(app, record);
    }
    record.emit_surfaces(app);
}

fn send_reply(
    app: &AppHandle,
    record: &Arc<InstanceRealm>,
    request_id: &str,
    payload: Value,
) -> Result<(), &'static str> {
    post_message(app, record, payload)?;
    record
        .state
        .lock()
        .map_err(|_| UNAVAILABLE)?
        .pending
        .remove(request_id);
    Ok(())
}

fn post_message(
    app: &AppHandle,
    record: &Arc<InstanceRealm>,
    payload: Value,
) -> Result<(), &'static str> {
    if serde_json::to_vec(&payload).map_err(|_| INVALID)?.len() > MAX_MESSAGE_BYTES {
        return Err("component.local_bundle.message_too_large");
    }
    #[cfg(windows)]
    {
        let app_copy = app.clone();
        let record = Arc::clone(record);
        app.run_on_main_thread(move || {
            if record.current(&app_copy).is_ok() {
                let _ =
                    windows::with_realm(&record.runtime.source.canonical_runtime_ref, |realm| {
                        realm.post_json(&payload)
                    });
            }
        })
        .map_err(|_| UNAVAILABLE)?;
    }
    #[cfg(not(windows))]
    let _ = (app, record);
    Ok(())
}

fn schedule_presentation(app: &AppHandle, record: &Arc<InstanceRealm>) -> Result<(), &'static str> {
    #[cfg(windows)]
    {
        let app_copy = app.clone();
        let record = Arc::clone(record);
        app.run_on_main_thread(move || {
            if record.current(&app_copy).is_err() {
                retire_record(&app_copy, &record, STALE);
                return;
            }
            if windows::present(&app_copy, &record).is_err() {
                retire_record(&app_copy, &record, "component.local_bundle.layout_failed");
            }
        })
        .map_err(|_| UNAVAILABLE)?;
    }
    #[cfg(not(windows))]
    let _ = (app, record);
    Ok(())
}

#[cfg(windows)]
#[path = "component_local_realm_windows.rs"]
mod windows;

#[cfg(test)]
#[path = "component_local_realm_tests.rs"]
mod tests;
