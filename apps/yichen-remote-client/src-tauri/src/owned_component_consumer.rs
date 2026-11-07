//! Native-only proof facade. Registered only by the owned-consumer-fixture feature.
//! Every request still enters the original finite port and authenticated transport.
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    LlmToolboxAssetBinding, SystemFilePickerMode, SystemFilePickerRequest,
    SystemFilePickerSelection, SystemFilePickerSelectionStatus,
};
use yichen_file_worker::FileWorkerConfig;
use yichen_interconnect::client::{ClientError, random_hex};

use crate::component_file_assets::{LocalSaveRequest, NativeFileDialogs};
use crate::component_projection::{
    AdmittedRequest, BundledCatalog, ComponentProjectionOwner, OpenRequest, OpenWork, PortLease,
};
use crate::component_userdata_bulk::{
    USER_DATA_BRIDGE_BYTES, USER_DATA_LIST_MAX_BYTES, USER_DATA_MAX_BYTES,
};
use crate::{RemoteClient, SourceSelection};

#[derive(Clone, Debug, Serialize)]
pub struct ComponentFacts {
    pub component_id: String,
    pub component_version: String,
    pub instance_id: String,
}

struct Display {
    port: Arc<PortLease>,
    open: Option<OpenWork>,
}

#[derive(Default)]
struct UserDataCalls {
    replace: Option<PendingReplace>,
    result: Option<PendingResult>,
}

struct PendingReplace {
    port_id: String,
    call_id: String,
    relative_path: String,
    bytes: Vec<u8>,
    stage_ref: Option<String>,
    offset: usize,
    sealed: Option<SealedStage>,
}

struct PendingResult {
    port_id: String,
    call_id: String,
    relative_path: String,
    kind: ResultKind,
    reference: Option<ResultReference>,
    bytes: Vec<u8>,
    inspected_empty: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StageStart {
    stage_ref: String,
    next_offset: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StageProgress {
    next_offset: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SealedStage {
    stage_ref: String,
    size_bytes: u32,
    sha256: String,
    prepared_fingerprint: String,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ResultKind {
    FileBytes,
    ListJson,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultReference {
    result_ref: String,
    kind: ResultKind,
    size_bytes: u32,
    sha256: String,
    prepared_fingerprint: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultChunk {
    result_ref: String,
    offset: u32,
    next_offset: u32,
    size_bytes: u32,
    sha256: String,
    prepared_fingerprint: String,
    bytes: Vec<u8>,
}

/// No port, captured session, native path or generic invoke is exported.
pub struct OwnedComponentConsumer {
    owner: ComponentProjectionOwner,
    request: OpenRequest,
    catalog: BundledCatalog,
    root: PathBuf,
    config: FileWorkerConfig,
    display: Mutex<Display>,
    // SDK correlation only. The original native ToolIntent owns every effect.
    userdata: Mutex<UserDataCalls>,
}

impl OwnedComponentConsumer {
    pub fn open(
        client: RemoteClient,
        selection: &SourceSelection,
        owned_root: &Path,
        catalog_bytes: &[u8],
        component_id: &str,
        component_version: &str,
        config: FileWorkerConfig,
    ) -> Result<Self, ClientError> {
        let root = checked_root(owned_root)?;
        let catalog = BundledCatalog::parse(catalog_bytes)?;
        let request = OpenRequest {
            component_id: component_id.into(),
            component_version: component_version.into(),
            view_id: None,
            viewport_style_id: None,
            canonical_file_media_seed: None,
        };
        let owner = ComponentProjectionOwner::new(client);
        let display = open_display(&owner, selection, &request, &catalog)?;
        Ok(Self {
            owner,
            request,
            catalog,
            root,
            config,
            display: Mutex::new(display),
            userdata: Mutex::new(UserDataCalls::default()),
        })
    }

    pub fn facts(&self) -> Result<ComponentFacts, ClientError> {
        let display = self
            .display
            .lock()
            .map_err(|_| "component.port_unavailable")?;
        Ok(ComponentFacts {
            component_id: display.port.instance.component_id.clone(),
            component_version: display.port.instance.component_version.clone(),
            instance_id: display.port.instance.instance_id.clone(),
        })
    }

    pub fn retire_display(&self) -> Result<(), ClientError> {
        let mut display = self
            .display
            .lock()
            .map_err(|_| "component.port_unavailable")?;
        self.owner.retire(&display.port.id)?;
        // The fixture never creates a child UI. Dropping its actual OpenWork
        // records that fact; it does not pretend a Wry window was destroyed.
        drop(display.open.take());
        self.owner.complete_drop(&[display.port.id.clone()])?;
        self.owner.close_retired(&[display.port.id.clone()])?;
        Ok(())
    }

    pub fn reopen(&self, selection: &SourceSelection) -> Result<ComponentFacts, ClientError> {
        let mut display = self
            .display
            .lock()
            .map_err(|_| "component.port_unavailable")?;
        if display.open.is_some() {
            return Err("component.view_already_open".into());
        }
        *display = open_display(&self.owner, selection, &self.request, &self.catalog)?;
        Ok(ComponentFacts {
            component_id: display.port.instance.component_id.clone(),
            component_version: display.port.instance.component_version.clone(),
            instance_id: display.port.instance.instance_id.clone(),
        })
    }

    fn port(&self) -> Result<Arc<PortLease>, ClientError> {
        self.display
            .lock()
            .map_err(|_| "component.port_unavailable".into())
            .map(|display| display.port.clone())
    }

    fn tool(
        &self,
        request_id: &str,
        method: &'static str,
        args: Value,
    ) -> Result<Value, ClientError> {
        let port = self.port()?;
        let body = request_body(request_id, method, args)?;
        let mut request = port.admit(&body)?;
        request.execute()
    }

    pub fn tool_support(&self) -> Result<Value, ClientError> {
        self.tool("owned-support", "toolSupport", json!({}))
    }

    pub fn user_data_write(
        &self,
        request_id: &str,
        path: &str,
        bytes: &[u8],
    ) -> Result<Value, ClientError> {
        let port = self.port()?;
        if !port.is_current() {
            return Err("remote.request_context_changed".into());
        }
        if bytes.len() > USER_DATA_MAX_BYTES {
            return Err("component.port_request_invalid".into());
        }
        let mut calls = self.userdata.lock().map_err(|_| "remote.control_busy")?;
        if let Some(operation) = &calls.replace {
            if operation.port_id != port.id {
                return Err("remote.request_context_changed".into());
            }
            if operation.call_id != request_id
                || operation.relative_path != path
                || operation.bytes != bytes
            {
                return Err("remote.idempotency_conflict".into());
            }
        } else {
            calls.replace = Some(PendingReplace {
                port_id: port.id.clone(),
                call_id: request_id.into(),
                relative_path: path.into(),
                bytes: bytes.to_vec(),
                stage_ref: None,
                offset: 0,
                sealed: None,
            });
        }
        let operation = calls.replace.as_mut().expect("installed above");
        if operation.stage_ref.is_none() {
            let started: StageStart = userdata_reply(self.userdata_bulk(
                &port,
                "userDataReplaceBegin",
                json!({"call_id":operation.call_id,"relative_path":operation.relative_path,
                    "size_bytes":operation.bytes.len()}),
            )?)?;
            if !userdata_hash(&started.stage_ref) || started.next_offset != 0 {
                return Err("remote.capability_response_binding_invalid".into());
            }
            operation.stage_ref = Some(started.stage_ref);
        }
        let stage_ref = operation.stage_ref.as_ref().expect("begun above");
        while operation.offset < operation.bytes.len() {
            let end = (operation.offset + USER_DATA_BRIDGE_BYTES).min(operation.bytes.len());
            let progress: StageProgress = userdata_reply(self.userdata_bulk(
                &port,
                "userDataReplaceChunk",
                json!({"call_id":operation.call_id,"stage_ref":stage_ref,"offset":operation.offset,
                    "bytes":&operation.bytes[operation.offset..end]}),
            )?)?;
            if progress.next_offset as usize != end {
                return Err("remote.capability_response_binding_invalid".into());
            }
            operation.offset = end;
        }
        if operation.sealed.is_none() {
            let sealed: SealedStage = userdata_reply(self.userdata_bulk(
                &port,
                "userDataReplaceSeal",
                json!({"call_id":operation.call_id,"stage_ref":stage_ref}),
            )?)?;
            if sealed.stage_ref != *stage_ref
                || sealed.size_bytes as usize != operation.bytes.len()
                || sealed.sha256 != format!("{:x}", Sha256::digest(&operation.bytes))
                || !userdata_hash(&sealed.prepared_fingerprint)
            {
                return Err("remote.capability_response_binding_invalid".into());
            }
            operation.sealed = Some(sealed);
        }
        let sealed = operation.sealed.as_ref().expect("sealed above");
        let result = self.userdata_bulk(
            &port,
            "userDataReplaceSealed",
            json!({"call_id":operation.call_id,"stage_ref":stage_ref,
                "prepared_fingerprint":sealed.prepared_fingerprint}),
        )?;
        if result != json!({"applied":true}) {
            return Err("remote.mutation_effect_uncertain".into());
        }
        calls.replace = None;
        Ok(result)
    }

    pub fn user_data_read(&self, path: &str) -> Result<Value, ClientError> {
        Ok(json!({"bytes":self.userdata_receive(path, ResultKind::FileBytes)?}))
    }

    pub fn user_data_list(&self) -> Result<Value, ClientError> {
        let bytes = self
            .userdata_receive("", ResultKind::ListJson)?
            .ok_or("remote.capability_response_invalid")?;
        let result: Value =
            serde_json::from_slice(&bytes).map_err(|_| "remote.capability_response_invalid")?;
        let package = yichen_standard_tools::component_user_data_package();
        let tool = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == yichen_standard_tools::COMPONENT_USER_DATA_LIST_TOOL_ID)
            .ok_or("component.tool_unsupported")?;
        if !jsonschema::is_valid(&tool.output_schema, &result) {
            return Err("remote.capability_response_invalid".into());
        }
        Ok(result)
    }

    fn userdata_bulk(
        &self,
        port: &Arc<PortLease>,
        method: &'static str,
        args: Value,
    ) -> Result<Value, ClientError> {
        let body = request_body(&random_hex::<16>()?, method, args)?;
        let mut request = port.admit(&body)?;
        if !request.is_userdata_bulk_request() {
            return Err("component.tool_unsupported".into());
        }
        let result = request.execute_userdata_bulk(self.config.clone())?;
        if !port.is_current() {
            return Err(if method == "userDataReplaceSealed" {
                "remote.mutation_effect_uncertain"
            } else {
                "remote.request_context_changed"
            }
            .into());
        }
        Ok(result)
    }

    fn userdata_receive(
        &self,
        path: &str,
        kind: ResultKind,
    ) -> Result<Option<Vec<u8>>, ClientError> {
        let port = self.port()?;
        if !port.is_current() {
            return Err("remote.request_context_changed".into());
        }
        let mut calls = self.userdata.lock().map_err(|_| "remote.control_busy")?;
        if let Some(operation) = &calls.result {
            if operation.port_id != port.id {
                return Err("remote.request_context_changed".into());
            }
            if operation.relative_path != path || operation.kind != kind {
                return Err("remote.idempotency_conflict".into());
            }
        } else {
            calls.result = Some(PendingResult {
                port_id: port.id.clone(),
                call_id: random_hex::<16>()?,
                relative_path: path.into(),
                kind,
                reference: None,
                bytes: Vec::new(),
                inspected_empty: false,
            });
        }
        let operation = calls.result.as_mut().expect("installed above");
        if operation.reference.is_none() {
            let received = self.userdata_bulk(
                &port,
                match kind {
                    ResultKind::FileBytes => "userDataBulkRead",
                    ResultKind::ListJson => "userDataBulkList",
                },
                json!({"call_id":operation.call_id,"relative_path":operation.relative_path}),
            )?;
            if received.is_null() {
                if kind != ResultKind::FileBytes {
                    return Err("remote.capability_response_invalid".into());
                }
                calls.result = None;
                return Ok(None);
            }
            let reference: ResultReference = userdata_reply(received)?;
            let maximum = match kind {
                ResultKind::FileBytes => USER_DATA_MAX_BYTES,
                ResultKind::ListJson => USER_DATA_LIST_MAX_BYTES,
            };
            if reference.kind != kind
                || reference.size_bytes as usize > maximum
                || !userdata_hash(&reference.result_ref)
                || !userdata_hash(&reference.sha256)
                || !userdata_hash(&reference.prepared_fingerprint)
            {
                return Err("remote.capability_response_binding_invalid".into());
            }
            operation.bytes = Vec::with_capacity(reference.size_bytes as usize);
            operation.reference = Some(reference);
        }
        let reference = operation.reference.as_ref().expect("received above");
        while operation.bytes.len() < reference.size_bytes as usize
            || (reference.size_bytes == 0 && !operation.inspected_empty)
        {
            let offset = operation.bytes.len();
            let length = USER_DATA_BRIDGE_BYTES.min(reference.size_bytes as usize - offset);
            let chunk: ResultChunk = userdata_reply(self.userdata_bulk(
                &port,
                "userDataResultRead",
                json!({"call_id":operation.call_id,"result_ref":reference.result_ref,
                    "offset":offset,"max_bytes":USER_DATA_BRIDGE_BYTES}),
            )?)?;
            if chunk.result_ref != reference.result_ref
                || chunk.offset as usize != offset
                || chunk.next_offset as usize != offset + length
                || chunk.size_bytes != reference.size_bytes
                || chunk.sha256 != reference.sha256
                || chunk.prepared_fingerprint != reference.prepared_fingerprint
                || chunk.bytes.len() != length
            {
                return Err("remote.capability_response_binding_invalid".into());
            }
            operation.bytes.extend_from_slice(&chunk.bytes);
            if reference.size_bytes == 0 {
                operation.inspected_empty = true;
            }
        }
        if format!("{:x}", Sha256::digest(&operation.bytes)) != reference.sha256 {
            return Err("remote.capability_response_binding_invalid".into());
        }
        let released = self.userdata_bulk(
            &port,
            "userDataResultRelease",
            json!({"call_id":operation.call_id,"result_ref":reference.result_ref}),
        )?;
        if !released.is_null() {
            return Err("remote.capability_response_invalid".into());
        }
        let bytes = std::mem::take(&mut operation.bytes);
        calls.result = None;
        Ok(Some(bytes))
    }

    /// Chooser substitution is Rust-only and confined to this exact new root.
    /// Actual registry admission, held entities and byte I/O are not substituted.
    pub fn select_asset_work(
        &self,
        request_id: &str,
        asset_id: &str,
        selected: &Path,
    ) -> Result<OwnedAssetWork, ClientError> {
        let selected = selected
            .canonicalize()
            .map_err(|_| "owned_fixture.file_unavailable")?;
        if !selected.starts_with(&self.root) || !selected.is_file() {
            return Err("owned_fixture.file_outside_root".into());
        }
        let port = self.port()?;
        let selection_request = SystemFilePickerRequest {
            request_id: format!("{request_id}-select"),
            mode: SystemFilePickerMode::Files,
            multiple: false,
            recursive: false,
            title: None,
            filters: vec![],
            purpose: "owned_component.small_input".into(),
        };
        selection_request
            .validate()
            .map_err(|_| "owned_fixture.selection_invalid")?;
        let body = request_body(
            &selection_request.request_id,
            "fileSelect",
            json!({"request":&selection_request}),
        )?;
        let mut request = port.admit(&body)?;
        let mut chooser = OwnedChooser {
            root: self.root.clone(),
            selected: Some(selected),
        };
        let selection: SystemFilePickerSelection =
            serde_json::from_value(request.execute_file(self.config.clone(), &mut chooser)?)
                .map_err(|_| "owned_fixture.selection_invalid")?;
        selection
            .validate()
            .map_err(|_| "owned_fixture.selection_invalid")?;
        if selection.status != SystemFilePickerSelectionStatus::Selected
            || selection.items.len() != 1
        {
            return Err("owned_fixture.selection_invalid".into());
        }
        drop(request);
        let body = request_body(
            request_id,
            "filePrepareAsset",
            json!({"asset_id":asset_id,"reference":selection.items[0].item_ref}),
        )?;
        let original = port.admit(&body)?;
        Ok(OwnedAssetWork {
            original,
            config: self.config.clone(),
            root: self.root.clone(),
        })
    }

    pub fn task_admission_status(&self, key: &str) -> Result<Value, ClientError> {
        self.tool(
            "owned-task-admission-status",
            "taskAdmissionStatus",
            json!({"caller_idempotency_key":key}),
        )
    }

    pub fn task_submit(
        &self,
        request_id: &str,
        original_args: Value,
    ) -> Result<Value, ClientError> {
        self.tool(request_id, "taskSubmit", original_args)
    }

    pub fn task_get(&self, execution_ref: &str) -> Result<Value, ClientError> {
        self.tool(
            "owned-task-get",
            "taskGet",
            json!({"execution_ref":execution_ref}),
        )
    }

    pub fn task_list(&self, cursor: Option<&str>) -> Result<Value, ClientError> {
        self.tool(
            "owned-task-list",
            "taskList",
            json!({"limit":25,"cursor":cursor}),
        )
    }

    pub fn task_report_pull(&self, execution_ref: &str) -> Result<Value, ClientError> {
        self.tool(
            "owned-task-report",
            "taskTerminalReportPull",
            json!({"execution_ref":execution_ref,"limit":1}),
        )
    }
}

impl Drop for OwnedComponentConsumer {
    fn drop(&mut self) {
        let _ = self.retire_display();
    }
}

/// The original admitted work, not another job, queue, descriptor or receipt.
pub struct OwnedAssetWork {
    original: AdmittedRequest,
    config: FileWorkerConfig,
    root: PathBuf,
}

impl OwnedAssetWork {
    pub fn run(mut self) -> Result<LlmToolboxAssetBinding, ClientError> {
        let mut chooser = OwnedChooser {
            root: self.root,
            selected: None,
        };
        let value = self.original.execute_file(self.config, &mut chooser)?;
        let binding: LlmToolboxAssetBinding =
            serde_json::from_value(value).map_err(|_| "owned_fixture.asset_binding_invalid")?;
        binding
            .validate()
            .map_err(|_| "owned_fixture.asset_binding_invalid")?;
        Ok(binding)
    }
}

fn open_display(
    owner: &ComponentProjectionOwner,
    selection: &SourceSelection,
    request: &OpenRequest,
    catalog: &BundledCatalog,
) -> Result<Display, ClientError> {
    let mut open = owner.begin_open(selection, request.clone(), catalog.clone())?;
    let port = open.execute()?;
    // Keep the genuine OpenWork alive instead of setting the UI-created flag.
    Ok(Display {
        port,
        open: Some(open),
    })
}

fn request_body(
    request_id: &str,
    method: &'static str,
    args: Value,
) -> Result<String, ClientError> {
    serde_json::to_string(&json!({"request_id":request_id,"method":method,"args":args}))
        .map_err(|_| "owned_fixture.request_invalid".into())
}

fn userdata_reply<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, ClientError> {
    serde_json::from_value(value).map_err(|_| "remote.capability_response_invalid".into())
}

fn userdata_hash(value: &str) -> bool {
    yichen_contracts::validate_transfer_sha256(value).is_ok()
}

fn checked_root(root: &Path) -> Result<PathBuf, ClientError> {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .map_err(|_| "owned_fixture.workspace_unavailable")?;
    let approved = workspace
        .join(".validation/component-consumer-20261009")
        .canonicalize()
        .map_err(|_| "owned_fixture.root_unavailable")?;
    let root = root
        .canonicalize()
        .map_err(|_| "owned_fixture.root_unavailable")?;
    if root.parent() != Some(approved.as_path())
        || !root.is_dir()
        || !root
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("actual-"))
    {
        return Err("owned_fixture.root_outside_approval".into());
    }
    Ok(root)
}

struct OwnedChooser {
    root: PathBuf,
    selected: Option<PathBuf>,
}

impl NativeFileDialogs for OwnedChooser {
    fn select(
        &mut self,
        _: &SystemFilePickerRequest,
    ) -> Result<Option<Vec<PathBuf>>, &'static str> {
        let selected = self
            .selected
            .take()
            .ok_or("owned_fixture.unexpected_dialog")?;
        let selected = selected
            .canonicalize()
            .map_err(|_| "owned_fixture.file_unavailable")?;
        if !selected.starts_with(&self.root) || !selected.is_file() {
            return Err("owned_fixture.file_outside_root");
        }
        Ok(Some(vec![selected]))
    }
    fn save(&mut self, _: &LocalSaveRequest) -> Result<Option<PathBuf>, &'static str> {
        Err("owned_fixture.unexpected_dialog")
    }
}
