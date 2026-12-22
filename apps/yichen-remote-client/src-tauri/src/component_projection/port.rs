use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use serde::Deserialize;
use serde_json::{Value, json};
use yichen_contracts::*;
use yichen_interconnect::client::ClientError;

use super::transport::Route;
use crate::state::NativeWork;

pub(crate) const MAX_MESSAGE_BYTES: usize = REMOTE_CONTROL_MAX_FRAME_BYTES;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthorRequest {
    pub request_id: String,
    method: String,
    args: Value,
}

impl AuthorRequest {
    pub fn parse(body: &str) -> Result<Self, &'static str> {
        if body.len() > MAX_MESSAGE_BYTES {
            return Err("component.port_message_too_large");
        }
        let value: Self =
            serde_json::from_str(body).map_err(|_| "component.port_request_invalid")?;
        if value.request_id.is_empty()
            || value.request_id.len() > 96
            || !value
                .request_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            || !value.args.is_object()
            || !(matches!(
                value.method.as_str(),
                "getStatus"
                    | "publishStatus"
                    | "getContent"
                    | "publishContent"
                    | "rejectContentPatch"
                    | "pullCommands"
                    | "acknowledgeCommand"
                    | "reportDiagnostic"
            ) || super::tool_port::is_tool_method(&value.method) || is_file_method(&value.method)
                || is_media_method(&value.method))
        {
            return Err("component.port_request_invalid");
        }
        Ok(value)
    }
}

pub(crate) struct PortLease {
    pub id: String,
    pub instance: ComponentInstanceRecord,
    pub binding: ComponentViewBinding,
    pub(super) route: Arc<Route>,
    pub(super) host_epoch: Arc<AtomicU64>,
    pub(super) generation: u64,
    active: AtomicBool,
    pending: Mutex<BTreeMap<String, Arc<AtomicBool>>>,
    pub(super) tool_state: super::tool_port::ToolPortState,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub(crate) file_assets: crate::component_file_assets::ComponentFileAssets,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub(crate) media_sources: crate::component_media_sources::ComponentMediaSources,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub(crate) canonical_file_media_seed: Option<crate::native_files::media_port::CanonicalFileMediaRequest>,
}

impl PortLease {
    /// Captured native facts only; file operations still validate this exact lease.
    pub(crate) fn native_file_context(&self) -> (&crate::RemoteClient, &crate::state::Scope, &RemoteAuthenticatedSession) {
        (&self.route.client, &self.route.scope, &self.route.session)
    }

    pub(crate) fn client_session_nonce(&self) -> &str { &self.route.nonce }

    /// An admitted native operation keeps its original source authority after display detachment.
    pub(crate) fn check_captured_source(&self) -> Result<(), ClientError> {
        self.route.check()
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub(crate) fn qualify_canonical_media_instance(&self) -> Result<(), ClientError> {
        if !self.is_current() {
            return Err("remote.request_context_changed".into());
        }
        let entry = self.route.invoke::<InstanceRuntimeEntry>(
            "component.instance_status_get",
            Some(json!({ "instance_id": self.instance.instance_id })),
        )?;
        if entry.instance.lifecycle != InstanceLifecycle::Active {
            return Err("media_source.reference_invalid".into());
        }
        self.status(entry)?;
        if !self.is_current() {
            return Err("remote.request_context_changed".into());
        }
        Ok(())
    }

    pub(super) fn new(
        id: String,
        instance: ComponentInstanceRecord,
        binding: ComponentViewBinding,
        route: Arc<Route>,
        host_epoch: Arc<AtomicU64>,
        generation: u64,
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        canonical_file_media_seed: Option<crate::native_files::media_port::CanonicalFileMediaRequest>,
    ) -> Self {
        Self {
            id,
            instance,
            binding,
            route,
            host_epoch,
            generation,
            active: AtomicBool::new(true),
            pending: Mutex::new(BTreeMap::new()),
            tool_state: Default::default(),
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            file_assets: Default::default(),
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            media_sources: Default::default(),
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            canonical_file_media_seed,
        }
    }

    pub fn retire(&self) {
        // Atomic revocation never waits behind a worker or cancels an already accepted Host effect.
        self.active.store(false, Ordering::Release);
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        self.file_assets.retire();
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        self.media_sources.retire();
    }

    pub fn is_current(&self) -> bool {
        if !self.active.load(Ordering::Acquire) {
            return false;
        }
        if self.host_epoch.load(Ordering::Acquire) != self.generation {
            self.retire();
            return false;
        }
        current_after_check(&self.active, self.route.check()).unwrap_or(false)
    }

    pub fn try_current(&self) -> Result<bool, &'static str> {
        if !self.active.load(Ordering::Acquire) {
            return Ok(false);
        }
        if self.host_epoch.load(Ordering::Acquire) != self.generation {
            self.retire();
            return Ok(false);
        }
        current_after_check(&self.active, self.route.try_check())
    }

    #[cfg(windows)]
    pub(crate) fn try_with_local_save_effect<T>(&self, effect: impl FnOnce() -> T) -> Result<T, &'static str> {
        if !self.locally_live() { return Err("remote.request_context_changed"); }
        let inner = self.route.client.core.inner.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => "remote.control_busy",
            std::sync::TryLockError::Poisoned(_) => "client.state_unavailable",
        })?;
        if !current_after_check(&self.active, self.route.check_inner(&inner, true))? || !self.locally_live() {
            return Err("remote.request_context_changed");
        }
        // Keep logout/source changes out of this bounded native step only.
        let result = effect();
        drop(inner);
        Ok(result)
    }

    pub fn locally_live(&self) -> bool {
        self.active.load(Ordering::Acquire)
            && self.host_epoch.load(Ordering::Acquire) == self.generation
    }

    // Wry has already allocated body. Bound it and retain the original native permit before queueing work.
    pub fn admit(self: &Arc<Self>, body: &str) -> Result<AdmittedRequest, &'static str> {
        if body.len() > MAX_MESSAGE_BYTES {
            return Err("component.port_message_too_large");
        }
        if !self.try_current()? {
            return Err("remote.request_context_changed");
        }
        let work = self.route.client.try_admit()?;
        let request = AuthorRequest::parse(body)?;
        let mut pending = self.pending.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => "remote.control_busy",
            std::sync::TryLockError::Poisoned(_) => "component.port_unavailable",
        })?;
        if !self.try_current()? {
            return Err("remote.request_context_changed");
        }
        pending.retain(|_, finished| !finished.load(Ordering::Acquire));
        if pending.contains_key(&request.request_id) {
            return Err("component.port_request_pending");
        }
        let finished = Arc::new(AtomicBool::new(false));
        pending.insert(request.request_id.clone(), finished.clone());
        Ok(AdmittedRequest {
            port: Arc::clone(self),
            request,
            finished,
            work: Some(work),
        })
    }

    fn execute(&self, request: &AuthorRequest) -> Result<Value, ClientError> {
        if !self.is_current() {
            return Err("remote.request_context_changed".into());
        }
        let component = &self.instance.component_id;
        let instance = &self.instance.instance_id;
        let result = match request.method.as_str() {
            "getStatus" => {
                decode::<Empty>(&request.args)?;
                self.route
                    .invoke::<InstanceRuntimeEntry>(
                        "component.instance_status_get",
                        Some(json!({"instance_id":instance})),
                    )
                    .and_then(|entry| self.status(entry))
            }
            "publishStatus" => {
                let args = decode::<PublishStatus>(&request.args)?;
                let payload = ComponentInstanceStatusPublishRequest {
                    instance_id: instance.clone(),
                    expected_runtime_revision: args.expected_runtime_revision,
                    status: args.status,
                };
                payload
                    .validate()
                    .map_err(|_| "component.port_request_invalid")?;
                self.route
                    .invoke(
                        "component.instance_status_publish",
                        Some(to_value(payload)?),
                    )
                    .and_then(|entry| self.status(entry))
            }
            "getContent" => {
                decode::<Empty>(&request.args)?;
                self.route
                    .invoke(
                        "component.content_get",
                        Some(
                            json!({"contract_version":COMPONENT_CONTENT_CONTRACT_VERSION,
                    "instance_id":instance}),
                        ),
                    )
                    .and_then(|state| self.content(state))
            }
            "publishContent" => {
                let args = decode::<PublishContent>(&request.args)?;
                let payload = ComponentContentPublishRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    component_id: component.clone(),
                    instance_id: instance.clone(),
                    expected_revision: args.expected_revision,
                    document: args.document,
                    applied_patch_ids: args.applied_patch_ids,
                };
                payload
                    .validate()
                    .map_err(|_| "component.port_request_invalid")?;
                self.route
                    .invoke("component.content_publish", Some(to_value(payload)?))
                    .and_then(|state| self.content(state))
            }
            "rejectContentPatch" => {
                let args = decode::<RejectPatch>(&request.args)?;
                if !args.cause.starts_with(&format!("{component}.")) {
                    return Err("component.port_request_invalid".into());
                }
                let payload = ComponentContentPatchRejectRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    component_id: component.clone(),
                    instance_id: instance.clone(),
                    expected_revision: args.expected_revision,
                    patch_id: args.patch_id,
                    cause: args.cause,
                };
                payload
                    .validate()
                    .map_err(|_| "component.port_request_invalid")?;
                self.route
                    .invoke("component.content_patch_reject", Some(to_value(payload)?))
                    .and_then(|state| self.content(state))
            }
            "pullCommands" => {
                let args = decode::<PullCommands>(&request.args)?;
                let payload = ComponentInstanceCommandPullRequest {
                    contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    instance_id: instance.clone(),
                    limit: args.limit,
                };
                payload
                    .validate()
                    .map_err(|_| "component.port_request_invalid")?;
                let result: ComponentInstanceCommandPullResult = self
                    .route
                    .invoke("component.instance_command_pull", Some(to_value(payload)?))?;
                result
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                if result.commands.iter().any(|command| {
                    command.component_id != *component || command.instance_id != *instance
                }) {
                    return Err("remote.capability_response_binding_invalid".into());
                }
                to_value(result)
            }
            "acknowledgeCommand" => {
                let args = decode::<AckCommand>(&request.args)?;
                let payload = ComponentInstanceCommandAckRequest {
                    contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    instance_id: instance.clone(),
                    command_id: args.command_id.clone(),
                };
                payload
                    .validate()
                    .map_err(|_| "component.port_request_invalid")?;
                let result: ComponentInstanceCommandAckResult = self
                    .route
                    .invoke("component.instance_command_ack", Some(to_value(payload)?))?;
                result
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                if result.acknowledged_command_id != args.command_id {
                    return Err("remote.capability_response_binding_invalid".into());
                }
                to_value(result)
            }
            "reportDiagnostic" => {
                let args = decode::<Diagnostic>(&request.args)?;
                if args.cause.len() > 128
                    || !args.cause.starts_with(&format!("{component}."))
                    || !args.cause.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || matches!(byte, b'.' | b'_')
                    })
                {
                    return Err("component.port_request_invalid".into());
                }
                self.route.client.core.diagnostics.record(
                    crate::FeedbackStage::Component,
                    Err("component.author_operation_failed"),
                    0,
                );
                Ok(Value::Null)
            }
            _ => Err("remote.capability_forbidden".into()),
        };
        result
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub(crate) fn finalize_component_asset(
        self: &Arc<Self>,
        identity: &UnifiedTransferIdentity,
        asset_id: &str,
        expected_sha256: &str,
        expected_size: u64,
    ) -> Result<LlmToolboxAssetBinding, ClientError> {
        super::tool_port::finalize_component_asset(self, identity, asset_id, expected_sha256, expected_size)
    }

    fn status(&self, entry: InstanceRuntimeEntry) -> Result<Value, ClientError> {
        entry
            .validate()
            .map_err(|_| "remote.capability_response_invalid")?;
        if entry.instance.owner_kind != InstanceOwnerKind::Component
            || entry.instance.owner_id != self.instance.component_id
            || entry.instance.instance_id != self.instance.instance_id
            || entry.instance.person_id != self.instance.person_id
            || entry.instance.workspace_id != self.instance.workspace_id
        {
            return Err("remote.capability_response_binding_invalid".into());
        }
        to_value(entry)
    }

    fn content(&self, state: ComponentContentState) -> Result<Value, ClientError> {
        state
            .validate()
            .map_err(|_| "remote.capability_response_invalid")?;
        if state.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.component_id != self.instance.component_id
                || snapshot.instance_id != self.instance.instance_id
        }) || state.pending_patches.iter().any(|patch| {
            patch.component_id != self.instance.component_id
                || patch.instance_id != self.instance.instance_id
        }) {
            return Err("remote.capability_response_binding_invalid".into());
        }
        to_value(state)
    }
}

pub(super) fn current_after_check(
    active: &AtomicBool,
    result: Result<(), ClientError>,
) -> Result<bool, &'static str> {
    match result {
        Ok(()) => Ok(active.load(Ordering::Acquire)),
        Err(error) if error.code() == "remote.control_busy" => Err("remote.control_busy"),
        Err(_) => {
            // An observed invalid source/session cannot revive when ambient state later returns.
            active.store(false, Ordering::Release);
            Ok(false)
        }
    }
}

pub(crate) struct AdmittedRequest {
    pub port: Arc<PortLease>,
    pub request: AuthorRequest,
    finished: Arc<AtomicBool>,
    work: Option<NativeWork>,
}

impl AdmittedRequest {
    pub fn execute(&mut self) -> Result<Value, ClientError> {
        if super::tool_port::is_tool_method(&self.request.method) {
            super::tool_port::execute_tool(&self.port, &self.request.request_id,
                &self.request.method, &self.request.args, &mut self.work)
        } else {
            self.port.execute(&self.request)
        }
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub fn is_file_request(&self) -> bool {
        is_file_method(&self.request.method)
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub fn is_userdata_bulk_request(&self) -> bool {
        super::tool_port::is_userdata_bulk_method(&self.request.method)
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub fn is_media_request(&self) -> bool {
        is_media_method(&self.request.method)
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub fn execute_media(
        &mut self,
        config: crate::native_files::NativeFileConfig,
    ) -> Result<Value, ClientError> {
        super::tool_port::execute_media(&self.port, &self.request.method,
            &self.request.args, &mut self.work, config)
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub fn execute_userdata_bulk(
        &mut self,
        config: crate::native_files::NativeFileConfig,
    ) -> Result<Value, ClientError> {
        super::tool_port::execute_userdata_bulk(
            &self.port, &self.request.request_id, &self.request.method,
            &self.request.args, &mut self.work, config,
        )
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub fn execute_file(
        &mut self,
        config: crate::native_files::NativeFileConfig,
        dialogs: &mut dyn crate::component_file_assets::NativeFileDialogs,
    ) -> Result<Value, ClientError> {
        crate::component_file_assets::execute_file(&self.port, &self.port.file_assets,
            &self.request.request_id, &self.request.method, &self.request.args, &mut self.work,
            config, dialogs)
    }
}

fn is_file_method(method: &str) -> bool {
    matches!(method, "fileSelect" | "fileEnumerate" | "fileRead" | "filePrepareAsset"
        | "fileRelease" | "fileRenew" | "fileSaveBegin" | "fileSaveChunk" | "fileSaveFinish")
}

fn is_media_method(method: &str) -> bool {
    cfg!(any(windows, target_os = "macos", target_os = "linux"))
        && matches!(method, "localMediaOpen" | "localMediaRelease"
            | "localMediaFingerprint" | "canonicalFileMediaOpen")
}

impl Drop for AdmittedRequest {
    fn drop(&mut self) {
        // UI finalization is try-only: the next admission prunes this bounded completed marker.
        self.finished.store(true, Ordering::Release);
    }
}

fn decode<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, ClientError> {
    serde_json::from_value(value.clone()).map_err(|_| "component.port_request_invalid".into())
}
fn to_value(value: impl serde::Serialize) -> Result<Value, ClientError> {
    serde_json::to_value(value).map_err(|_| "remote.capability_response_invalid".into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PublishStatus {
    expected_runtime_revision: u64,
    status: InstanceStatusDraft,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PublishContent {
    expected_revision: u64,
    document: ComponentContentDocument,
    applied_patch_ids: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RejectPatch {
    expected_revision: u64,
    patch_id: String,
    cause: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PullCommands {
    limit: u16,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AckCommand {
    command_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Diagnostic {
    cause: String,
}
