use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::Manager;
use yichen_file_native::NativeDirectory;

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::llm_workbench::DesktopLlmWorkbenchState;
use crate::module_llm_workbench::{
    AuthorizedModuleWorkbenchScope, DesktopModuleLlmWorkbenchState, MODULE_TASK_PORT_REF,
    ModuleWorkbenchDeclaration, ModuleWorkbenchOwnerPort,
    ModuleWorkbenchTaskOperation as TaskOperation,
};
use crate::private_tool_host::{PrivateToolBinding, PrivateToolLoanPhase};
use crate::private_tool_runtime::task_draft::{
    NATIVE_TASK_DRAFT_IMAGE_MAX_BYTES, NATIVE_TASK_DRAFT_OPERATION, NativeTaskDraftAccess,
    NativeTaskDraftCall, NativeTaskDraftGrant, NativeTaskDraftImage, NativeTaskDraftResult,
};
use crate::private_tool_runtime::{
    DesktopPrivateToolState, PrivateToolLoanRegistration, RuntimeResourceHoldings,
};
use crate::private_tool_worker_assets::DesktopPrivateToolWorkerAssets;

use super::ocr::{ROUTE_CHANGED, local_ocr_enabled};
use super::{DatabaseWorker, Duration};

const MODULE_ID: &str = "yichen.resource_manager.database";
const FEATURES: &[&str] = &[
    "llm.task.submit",
    "llm.task.get",
    "llm.task.cancel",
    "llm.task.terminal_report.pull",
    "llm.task.terminal_report.ack",
];
const READ: &str = "db_slice_read";
const OCR_READ: &str = "db_ocr_read";
const OCR_RECORD: &str = "db_ocr_record";
const INVALID: &str = "resource_manager.database_slice_request_invalid";
const SCOPE: &str = "resource_manager.database_slice_scope_unavailable";
const INTERRUPTED: &str = "llm.workbench.module_task_interrupted_by_restart";
const RUNTIME_CHANGED: &str = "resource_manager.database_slice_runtime_changed";
const CAPACITY: &str = "resource_manager.database_slice_capacity";
const PREPARE: &str = "resource_manager.database_slice_tool_prepare_unavailable";
const ROUTE: &str = "resource_manager.database_slice_tool_route_unavailable";
const UNKNOWN: &str = "resource_manager.database_slice_submit_unconfirmed";
const RECEIPT: &str = "resource_manager.database_slice_receipt_invalid";
const TOOL_IO: &str = "resource_manager.database_slice_tool_outcome_unknown";
const IMAGE_INVALID: &str = "resource_manager.database_slice_source_image_invalid";
const REFUSED_BEFORE_ADOPTION: &str = "llm.workbench.private_tool.rejected_before_adoption";
const MAX_ORIGINAL_TASKS: usize = 64;
const MAX_TASKS_WITH_UNCONFIRMED_STATE: usize = 32;
const DRAFT_CALL_WAIT: Duration = Duration::from_secs(8);
const ORIGINAL_IMAGE_MAX_BYTES: u64 = 32 * 1024 * 1024;
const IMAGE_MAX_PIXELS: u64 = 40_000_000;
const RENDITION_MAX_DIMENSION: u32 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DatabaseTaskKind {
    Slice,
    Ocr,
}

struct TaskProfile {
    task_type: &'static str,
    business_key: &'static str,
    declaration_ref: &'static str,
    declaration_command: &'static str,
    command_id: &'static str,
    tools: &'static [&'static str],
    read_handler: &'static str,
}

impl DatabaseTaskKind {
    fn from_external(external: &str) -> Result<Self, &'static str> {
        if valid_ref(external, "database_slice_", 32) {
            Ok(Self::Slice)
        } else if valid_ref(external, "database_ocr_", 32) {
            Ok(Self::Ocr)
        } else {
            Err(INVALID)
        }
    }

    fn profile(self) -> &'static TaskProfile {
        match self {
            Self::Slice => &TaskProfile {
                task_type: "yichen.resource_database.slice",
                business_key: "resource_database_slice",
                declaration_ref: "declaration:resource-database-slice:v1",
                declaration_command: "database_slice_declaration",
                command_id: "resource.database_index.slice",
                tools: &[READ, "db_slice_notes", "db_slice_plan", "db_slice_annotate"],
                read_handler: READ,
            },
            Self::Ocr => &TaskProfile {
                task_type: "yichen.resource_database.ocr",
                business_key: "resource_database_ocr",
                declaration_ref: "declaration:resource-database-ocr:v1",
                declaration_command: "database_ocr_declaration",
                command_id: "resource.database_index.ocr",
                tools: &[OCR_READ, OCR_RECORD],
                read_handler: OCR_READ,
            },
        }
    }
}

#[derive(Default)]
pub(super) struct SliceTaskAuthority {
    original: Mutex<HashMap<String, Arc<OriginalTask>>>,
}

struct OriginalTask {
    scope: AuthorizedModuleWorkbenchScope,
    proof: Mutex<TaskProof>,
}

impl OriginalTask {
    fn require_original(&self, owner: &AuthenticatedInterconnectScope) -> Result<(), &'static str> {
        let session = self.scope.native_session();
        if !session.matches_owner(owner) {
            return Err(SCOPE);
        }
        if session.interruption_proof().is_some_and(|proof| {
            proof.matches(
                &owner.native.owner_person_id,
                &owner.native.personal_workspace_id,
                self.scope.runtime_instance_ref(),
            )
        }) {
            return Err(INTERRUPTED);
        }
        session.require_current().map_err(|_| SCOPE)
    }

    fn require_submit_runtime(
        &self,
        owner: &AuthenticatedInterconnectScope,
        expected: &str,
    ) -> Result<(), &'static str> {
        if self.scope.runtime_instance_ref() != expected || self.require_original(owner).is_err() {
            return Err(RUNTIME_CHANGED);
        }
        Ok(())
    }
}

#[derive(Default)]
struct TaskProof {
    registration: Option<PrivateToolLoanRegistration>,
    execution: Option<String>,
    report: Option<String>,
    acknowledged: bool,
    released: Option<Value>,
    // Only a capacity tombstone. An interruption never proves ACK or loan return.
    retired_at: Option<Instant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskRequest {
    external_task_ref: String,
    #[serde(default)]
    material_ref: Option<String>,
    #[serde(default)]
    runtime_instance_ref: Option<String>,
    task: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ObserveRequest {
    external_task_ref: String,
}

impl SliceTaskAuthority {
    pub(super) fn require_submit(&self, worker: &DatabaseWorker) -> Result<Value, &'static str> {
        let runtime = Self::current_submit_runtime(worker)?;
        let interrupted = self.retire_interrupted(&worker.scope)?;
        Ok(json!({"runtime_instance_ref":runtime, "interrupted_originals":interrupted}))
    }

    fn current_submit_runtime(worker: &DatabaseWorker) -> Result<String, &'static str> {
        worker.require_current()?;
        let workbench = worker.app.state::<DesktopLlmWorkbenchState>();
        let trace = crate::ipc::fresh_trace()?;
        let session = workbench
            .runtime_bridge()
            .capture_native_session(&worker.scope, &trace)
            .map_err(|_| ROUTE)?;
        let controls = workbench
            .observe_control_snapshot(&worker.scope.native.owner_person_id, trace)
            .map_err(|_| ROUTE)?;
        if !configured_for_chat(&controls) {
            return Err(ROUTE);
        }
        worker.require_current()?;
        session.require_current().map_err(|_| ROUTE)?;
        Ok(session.runtime_instance_ref().to_owned())
    }

    pub(super) fn request(
        &self,
        worker: &Arc<DatabaseWorker>,
        args: Value,
    ) -> Result<Value, &'static str> {
        let mut request: TaskRequest = serde_json::from_value(args).map_err(|_| INVALID)?;
        let kind = DatabaseTaskKind::from_external(&request.external_task_ref)?;
        let operation = task_operation(&mut request.task)?;
        if operation == TaskOperation::Submit {
            return self.submit(worker, request, kind);
        }
        if request.material_ref.is_some() || request.runtime_instance_ref.is_some() {
            return Err(INVALID);
        }
        let r = self
            .original
            .lock()
            .map_err(|_| SCOPE)?
            .get(&request.external_task_ref)
            .cloned()
            .ok_or(SCOPE)?;
        let mut proof = r.proof.lock().map_err(|_| SCOPE)?;
        worker.require_current()?;
        r.require_original(&worker.scope)?;
        if proof.registration.is_none() || proof.released.is_some() {
            return Err(SCOPE);
        }
        validate_observation(operation, &request.external_task_ref, &request.task, &proof)?;
        let identity = worker.app.state::<DesktopIdentityState>();
        let workbench = worker.app.state::<DesktopLlmWorkbenchState>();
        let trace = crate::ipc::fresh_trace()?;
        let response = if operation == TaskOperation::TerminalReportAck {
            // Observe the actual loan's return before retiring its Module grant.
            // The convenience ACK helper retires the grant immediately and discards that proof.
            let mut task = request.task.clone();
            task["schema_version"] = json!("2.0");
            task["operation"] = json!(operation.standard_operation());
            if task.get("reason").is_none() {
                task["reason"] = Value::Null;
            }
            workbench.module_task_request(&identity, &r.scope, operation, trace, task, None)?
        } else {
            r.scope.task_request(
                &identity,
                &workbench,
                operation,
                trace,
                request.task.clone(),
            )?
        };
        worker.require_current()?;
        r.require_original(&worker.scope)?;
        validate_reply(&response, operation)?;
        match operation {
            TaskOperation::Get
                if response.get("execution_ref").and_then(Value::as_str)
                    != proof.execution.as_deref() =>
            {
                return Err(RECEIPT);
            }
            TaskOperation::TerminalReportPull => {
                bind_report(&response, &request.external_task_ref, &mut proof)?
            }
            TaskOperation::TerminalReportAck => {
                if response.get("report_ref").and_then(Value::as_str) != proof.report.as_deref()
                    || response["acknowledged"] != true
                    || response["caller_idempotency_key"] != request.task["caller_idempotency_key"]
                    || response["disposition"] != request.task["disposition"]
                    || !response["error"].is_null()
                {
                    return Err(RECEIPT);
                }
                proof.acknowledged = true;
            }
            _ => {}
        }
        Ok(response)
    }

    fn submit(
        &self,
        worker: &Arc<DatabaseWorker>,
        mut request: TaskRequest,
        kind: DatabaseTaskKind,
    ) -> Result<Value, &'static str> {
        let profile = kind.profile();
        let external = &request.external_task_ref;
        let expected = request.runtime_instance_ref.as_deref().ok_or(INVALID)?;
        validate_submit_task(profile, external, &request.task)?;
        let material =
            MaterialRoot::capture(&worker.root, request.material_ref.ok_or(INVALID)?, kind)?;
        if Self::current_submit_runtime(worker)? != expected {
            return Err(RUNTIME_CHANGED);
        }
        let declaration = worker
            .command(
                profile.declaration_command,
                json!({}),
                false,
                Duration::from_secs(4),
            )
            .map_err(|_| PREPARE)?;
        validate_declaration(profile, &declaration)?;
        let declaration = ModuleWorkbenchDeclaration::new(
            MODULE_ID,
            "1",
            profile.declaration_ref,
            FEATURES,
            &[profile.task_type],
            Some(declaration),
        )?;
        let owner_instance = format!("resource-database:{}", external);
        let owner = Arc::new(SliceOwner {
            worker: Arc::downgrade(worker),
            owner_instance: owner_instance.clone(),
            external: external.clone(),
            material,
            kind,
        });
        let identity = worker.app.state::<DesktopIdentityState>();
        let workbench = worker.app.state::<DesktopLlmWorkbenchState>();
        let scope = worker
            .app
            .state::<DesktopModuleLlmWorkbenchState>()
            .capture_owner_scope(&identity, &workbench, &owner_instance, declaration, owner)
            .map_err(|_| SCOPE)?;
        let task = Arc::new(OriginalTask {
            scope,
            proof: Mutex::default(),
        });
        // Reserve once before asking the original Workbench to adopt the loan.
        // Ambiguity is stored on this Task; it never permits a second submit.
        let prepare_trace = crate::ipc::fresh_trace().map_err(|_| PREPARE)?;
        let submit_trace = crate::ipc::fresh_trace().map_err(|_| PREPARE)?;
        task.require_submit_runtime(&worker.scope, expected)?;
        self.reserve_original(external, &task)?;
        let tools = worker.app.state::<DesktopPrivateToolState>();
        let worker_assets = worker.app.state::<DesktopPrivateToolWorkerAssets>();
        let registration = match task.scope.prepare_private_tools(
            &identity,
            &workbench,
            &tools,
            &worker_assets,
            profile.command_id,
            external,
            prepare_trace,
            Some(profile.task_type),
        ) {
            Ok(registration) => registration,
            Err(_) => {
                let _ = task.scope.release(&identity, &workbench);
                self.remove_original(external, &task)?;
                return Err(PREPARE);
            }
        };
        {
            task.proof.lock().map_err(|_| SCOPE)?.registration = Some(registration.clone());
        }
        if kind == DatabaseTaskKind::Ocr {
            let route = local_ocr_enabled(&worker.app, &worker.scope)
                .and_then(|enabled| if enabled { Err(ROUTE_CHANGED) } else { Ok(()) });
            if let Err(code) = route {
                let _ =
                    task.scope
                        .release_unsubmitted_tools(&identity, &tools, &registration.loan_id);
                let _ = task.scope.release(&identity, &workbench);
                self.remove_original(external, &task)?;
                return Err(code);
            }
        }
        request.task["task_type_id"] = json!(profile.task_type);
        let attempt = task.scope.submit_with_private_tools_attempt(
            &worker.app,
            &identity,
            &workbench,
            &tools,
            &registration.loan_id,
            submit_trace,
            request.task,
        );
        let response = match attempt {
            Err(_)
            | Ok(crate::module_llm_workbench::ModuleTaskDispatchAttempt {
                result: Err(REFUSED_BEFORE_ADOPTION),
                ..
            }) => {
                // No adopted execution. The original broker decides whether this loan may be returned.
                let _ =
                    task.scope
                        .release_unsubmitted_tools(&identity, &tools, &registration.loan_id);
                let _ = task.scope.release(&identity, &workbench);
                self.remove_original(external, &task)?;
                return Err(REFUSED_BEFORE_ADOPTION);
            }
            Ok(attempt) => attempt.result.map_err(|_| UNKNOWN)?,
        };
        worker.require_current().map_err(|_| UNKNOWN)?;
        task.require_original(&worker.scope)?;
        validate_reply(&response, TaskOperation::Submit).map_err(|_| UNKNOWN)?;
        if response["task_port_ref"] != MODULE_TASK_PORT_REF
            || response["caller_idempotency_key"].as_str() != Some(external.as_str())
        {
            return Err(UNKNOWN);
        }
        match (
            response["admitted"].as_bool(),
            response["execution_ref"].as_str(),
        ) {
            (Some(true), Some(execution)) if valid_ref(execution, "task:", 64) => {
                let mut proof = task.proof.lock().map_err(|_| SCOPE)?;
                match proof.execution.as_deref() {
                    None => proof.execution = Some(execution.to_owned()),
                    Some(previous) if previous == execution => {}
                    _ => return Err(UNKNOWN),
                }
            }
            (Some(false), None) if response["execution_ref"].is_null() => {
                let _ =
                    task.scope
                        .release_unsubmitted_tools(&identity, &tools, &registration.loan_id);
                let _ = task.scope.release(&identity, &workbench);
                self.remove_original(external, &task)?;
            }
            _ => return Err(UNKNOWN),
        }
        Ok(response)
    }

    fn retire_interrupted(
        &self,
        owner: &AuthenticatedInterconnectScope,
    ) -> Result<HashMap<String, String>, &'static str> {
        let ledger = self.original.lock().map_err(|_| SCOPE)?;
        let mut interrupted = HashMap::new();
        for (external, entry) in ledger.iter() {
            // Every in-flight submit or observation holds a separate Arc. Do
            // not wait under the ledger lock or discard its last result.
            if Arc::strong_count(entry) != 1 || entry.require_original(owner) != Err(INTERRUPTED) {
                continue;
            }
            if let Ok(mut proof) = entry.proof.try_lock() {
                proof.retired_at.get_or_insert_with(Instant::now);
                interrupted.insert(
                    external.clone(),
                    entry.scope.runtime_instance_ref().to_owned(),
                );
            }
        }
        Ok(interrupted)
    }

    fn reserve_original(
        &self,
        external: &str,
        task: &Arc<OriginalTask>,
    ) -> Result<(), &'static str> {
        let mut ledger = self.original.lock().map_err(|_| SCOPE)?;
        if ledger.contains_key(external) {
            return Err(UNKNOWN);
        }
        let active = ledger
            .values()
            .filter(|entry| {
                entry
                    .proof
                    .try_lock()
                    .map_or(true, |proof| proof.retired_at.is_none())
            })
            .count();
        if active >= MAX_TASKS_WITH_UNCONFIRMED_STATE {
            return Err(CAPACITY);
        }
        if ledger.len() >= MAX_ORIGINAL_TASKS {
            let oldest = ledger
                .iter()
                .filter(|(_, entry)| Arc::strong_count(entry) == 1)
                .filter_map(|(key, entry)| {
                    entry
                        .proof
                        .try_lock()
                        .ok()?
                        .retired_at
                        .map(|when| (when, key.clone()))
                })
                .min_by_key(|(when, _)| *when)
                .map(|(_, key)| key)
                .ok_or(CAPACITY)?;
            ledger.remove(&oldest);
        }
        ledger.insert(external.to_owned(), Arc::clone(task));
        Ok(())
    }

    fn remove_original(
        &self,
        external: &str,
        original: &Arc<OriginalTask>,
    ) -> Result<(), &'static str> {
        let mut ledger = self.original.lock().map_err(|_| SCOPE)?;
        if ledger
            .get(external)
            .is_some_and(|candidate| Arc::ptr_eq(candidate, original))
        {
            ledger.remove(external);
        }
        Ok(())
    }

    pub(super) fn observe(
        &self,
        worker: &DatabaseWorker,
        args: Value,
    ) -> Result<Value, &'static str> {
        let request: ObserveRequest = serde_json::from_value(args).map_err(|_| INVALID)?;
        DatabaseTaskKind::from_external(&request.external_task_ref)?;
        let entry = self
            .original
            .lock()
            .map_err(|_| SCOPE)?
            .get(&request.external_task_ref)
            .cloned()
            .ok_or(SCOPE)?;
        let mut proof = entry.proof.lock().map_err(|_| SCOPE)?;
        entry.require_original(&worker.scope)?;
        if let Some(cached) = &proof.released {
            return Ok(cached.clone());
        }
        let Some(execution) = proof.execution.as_deref() else {
            return Ok(json!({"execution_ref":null,"released":false,"delivered_attachments":[]}));
        };
        let registration = proof.registration.as_ref().ok_or(SCOPE)?;
        let identity = worker.app.state::<DesktopIdentityState>();
        let tools = worker.app.state::<DesktopPrivateToolState>();
        let loan = entry.scope.observe_original_loan(
            &identity,
            &tools,
            registration,
            execution,
            &request.external_task_ref,
        )?;
        worker.require_current()?;
        entry.require_original(&worker.scope)?;
        let released = loan.phase == PrivateToolLoanPhase::Released
            && loan.root_observed
            && proof.acknowledged;
        let projection = json!({"execution_ref":execution, "loan_id":registration.loan_id,
            "phase": loan.phase, "root_observed":loan.root_observed, "attempt_count":loan.attempt_count,
            "released":released, "delivered_attachments":loan.delivered_attachments});
        if released {
            proof.released = Some(projection.clone());
            proof.retired_at = Some(Instant::now());
            drop(proof);
            let _ = entry
                .scope
                .release(&identity, &worker.app.state::<DesktopLlmWorkbenchState>());
        }
        Ok(projection)
    }
}

struct SliceOwner {
    worker: Weak<DatabaseWorker>,
    owner_instance: String,
    external: String,
    material: MaterialRoot,
    kind: DatabaseTaskKind,
}

impl ModuleWorkbenchOwnerPort for SliceOwner {
    fn authorize(
        &self,
        scope: &AuthenticatedInterconnectScope,
        declaration: &ModuleWorkbenchDeclaration,
        owner_instance: &str,
        feature: Option<&str>,
        task_type: Option<&str>,
    ) -> Result<(), &'static str> {
        let worker = self.worker.upgrade().ok_or(SCOPE)?;
        let profile = self.kind.profile();
        if !worker.matches(scope)
            || declaration.module_id() != MODULE_ID
            || declaration.declaration_ref() != profile.declaration_ref
            || declaration.module_version() != "1"
            || self.owner_instance != owner_instance
            || feature.is_some_and(|f| !FEATURES.contains(&f))
            || (feature == Some("llm.task.submit") && task_type != Some(profile.task_type))
        {
            return Err(SCOPE);
        }
        worker.require_current().map_err(|_| SCOPE)
    }

    fn capture_private_resources(
        &self,
        scope: &AuthenticatedInterconnectScope,
        _loan_id: &str,
    ) -> Result<RuntimeResourceHoldings, &'static str> {
        let worker = self
            .worker
            .upgrade()
            .filter(|worker| worker.matches(scope))
            .ok_or(SCOPE)?;
        worker.require_current().map_err(|_| SCOPE)?;
        Ok(RuntimeResourceHoldings::default())
    }

    fn capture_private_task_draft(
        &self,
        scope: &AuthenticatedInterconnectScope,
        loan_id: &str,
        prepared: &[PrivateToolBinding],
    ) -> Result<Option<NativeTaskDraftGrant>, &'static str> {
        let worker = self
            .worker
            .upgrade()
            .filter(|worker| worker.matches(scope))
            .ok_or(SCOPE)?;
        worker.require_current().map_err(|_| SCOPE)?;
        let kind = self.kind;
        let profile = kind.profile();
        if prepared.len() != profile.tools.len() {
            return Err(PREPARE);
        }
        let mut roles = Vec::new();
        let mut images = Vec::new();
        let mut handlers = BTreeSet::new();
        for binding in prepared {
            if binding.package_id != MODULE_ID
                || binding.package_version != 1
                || binding.host_operation != NATIVE_TASK_DRAFT_OPERATION
                || !profile.tools.contains(&binding.handler_ref.as_str())
                || !handlers.insert(binding.handler_ref.as_str())
            {
                return Err(PREPARE);
            }
            let access = if binding.handler_ref == profile.read_handler {
                images.push(binding.clone());
                NativeTaskDraftAccess::Read
            } else {
                NativeTaskDraftAccess::Write
            };
            roles.push((binding.clone(), access));
        }
        let worker = self.worker.clone();
        let material = self.material.clone();
        let loan = loan_id.to_owned();
        let external = self.external.clone();
        let expected = external.clone();
        NativeTaskDraftGrant::new(&external, roles, move |call| {
            let worker = worker.upgrade().ok_or(SCOPE)?;
            if call.loan_id != loan || call.external_task_ref != expected || !worker.is_live() {
                return Err(SCOPE);
            }
            execute_draft(&worker, &material, kind, call)
        })?
        .with_image_delivery(images)
        .map(Some)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftReply {
    outcome: String,
    result: Value,
    written_bytes: u64,
    attachment: Option<DraftImage>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftImage {
    attachment_ref: String,
    relative_path: String,
    sha256: String,
    mime_type: String,
    size_bytes: u64,
    inline: bool,
    source_relative_path: Option<String>,
    visual_rendition: Option<VisualRendition>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct VisualRendition {
    source_sha256: String,
    source_size_bytes: u64,
    source_width: u32,
    source_height: u32,
    orientation: u16,
    width: u32,
    height: u32,
    method: String,
}

fn execute_draft(
    worker: &DatabaseWorker,
    material: &MaterialRoot,
    kind: DatabaseTaskKind,
    call: NativeTaskDraftCall<'_>,
) -> Result<NativeTaskDraftResult, &'static str> {
    worker.require_current().map_err(|_| SCOPE)?;
    let read_handler = kind.profile().read_handler;
    let read = call.binding.handler_ref == read_handler;
    if read && kind == DatabaseTaskKind::Ocr && !is_ocr_image_request(call.arguments) {
        return Err(IMAGE_INVALID);
    }
    let wait = call
        .deadline
        .saturating_duration_since(Instant::now())
        .min(DRAFT_CALL_WAIT);
    if wait.is_zero() {
        return Err(TOOL_IO);
    }
    let request = json!({"external_task_ref":call.external_task_ref,"handler":call.binding.handler_ref,"arguments":call.arguments});
    let reply = worker
        .command(
            "database_slice_tool",
            request,
            call.access == NativeTaskDraftAccess::Write,
            wait,
        )
        .map_err(|_| TOOL_IO)?;
    let answer: DraftReply = serde_json::from_value(reply).map_err(|_| TOOL_IO)?;
    if !answer.result.is_object() || answer.result.get("inline_attachment_refs").is_some() {
        return Err(TOOL_IO);
    }
    if answer.outcome == "validation_failed"
        && answer.written_bytes == 0
        && answer.attachment.is_none()
    {
        return Ok(NativeTaskDraftResult::validation_failed(answer.result));
    }
    if answer.outcome != "succeeded"
        || (call.access == NativeTaskDraftAccess::Read && answer.written_bytes != 0)
    {
        return Err(TOOL_IO);
    }
    let read_image = read && call.arguments["mode"] == "image";
    let image = match (read_image, answer.attachment) {
        (true, Some(image)) => Some(material.image(
            image,
            &answer.result,
            call.arguments,
            read_handler,
            call.deadline,
        )?),
        (false, None) => None,
        _ => return Err(IMAGE_INVALID),
    };
    worker.require_current().map_err(|_| SCOPE)?;
    let result = NativeTaskDraftResult::new(answer.result, answer.written_bytes);
    Ok(match image {
        Some(image) => result.with_inline_image(image),
        None => result,
    })
}

fn is_ocr_image_request(args: &Value) -> bool {
    args.as_object().is_some_and(|object| object.len() == 2)
        && args["mode"] == "image"
        && args["image_block"]
            .as_u64()
            .is_some_and(|page| (1..=u64::from(u32::MAX)).contains(&page))
}

#[derive(Clone)]
struct MaterialRoot {
    relative: String,
    anchor: NativeDirectory,
}

impl MaterialRoot {
    fn capture(
        root: &Path,
        relative: String,
        kind: DatabaseTaskKind,
    ) -> Result<Self, &'static str> {
        let names = material_segments(&relative, kind)?;
        let mut anchor = NativeDirectory::open_trusted(root).map_err(|_| INVALID)?;
        for segment in names {
            anchor = anchor
                .open_directory(OsStr::new(segment))
                .map_err(|_| INVALID)?;
        }
        Ok(Self { relative, anchor })
    }

    fn image(
        &self,
        image: DraftImage,
        result: &Value,
        args: &Value,
        read_handler: &str,
        deadline: Instant,
    ) -> Result<NativeTaskDraftImage, &'static str> {
        let sources = asset_names(&self.relative, &image, result, args, read_handler)?;
        let assets = self
            .anchor
            .open_directory(OsStr::new("assets"))
            .map_err(|_| IMAGE_INVALID)?;
        let bytes = read_asset(&assets, sources.delivered, image.size_bytes, deadline)?;
        let dims = dimensions(&bytes, &image.mime_type)?;
        if let Some((original, source_media, rendition)) = sources.original {
            let source = read_asset(&assets, original, rendition.source_size_bytes, deadline)?;
            if format!("{:x}", Sha256::digest(&source)) != rendition.source_sha256
                || dimensions(&source, source_media)?
                    != (rendition.source_width, rendition.source_height)
                || dims != (rendition.width, rendition.height)
            {
                return Err(IMAGE_INVALID);
            }
        }
        if Instant::now() >= deadline {
            return Err(TOOL_IO);
        }
        NativeTaskDraftImage::new(
            &image.attachment_ref,
            &image.mime_type,
            &image.sha256,
            bytes,
        )
    }
}

fn read_asset(
    assets: &NativeDirectory,
    name: &str,
    size: u64,
    deadline: Instant,
) -> Result<Vec<u8>, &'static str> {
    let mut file = assets
        .open_file(OsStr::new(name), false)
        .map_err(|_| IMAGE_INVALID)?;
    let snapshot = file.snapshot().map_err(|_| IMAGE_INVALID)?;
    if snapshot.length != size {
        return Err(IMAGE_INVALID);
    }
    let mut bytes = Vec::with_capacity(size as usize);
    let mut offset = 0;
    while offset < size {
        if Instant::now() >= deadline {
            return Err(TOOL_IO);
        }
        let len = (size - offset).min(256 * 1024) as u32;
        bytes.extend(
            file.read_range(snapshot, offset, len)
                .map_err(|_| IMAGE_INVALID)?,
        );
        offset += u64::from(len);
    }
    Ok(bytes)
}

fn dimensions(bytes: &[u8], mime_type: &str) -> Result<(u32, u32), &'static str> {
    let format = match mime_type {
        "image/png" => image::ImageFormat::Png,
        "image/jpeg" => image::ImageFormat::Jpeg,
        "image/gif" => image::ImageFormat::Gif,
        "image/webp" => image::ImageFormat::WebP,
        _ => return Err(IMAGE_INVALID),
    };
    let size = image::ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .map_err(|_| IMAGE_INVALID)?;
    if size.0 == 0 || size.1 == 0 || u64::from(size.0) * u64::from(size.1) > IMAGE_MAX_PIXELS {
        return Err(IMAGE_INVALID);
    }
    Ok(size)
}

fn material_segments(path: &str, kind: DatabaseTaskKind) -> Result<[&str; 5], &'static str> {
    let parts: Vec<_> = path.split('/').collect();
    let parts: [&str; 5] = parts.try_into().map_err(|_| INVALID)?;
    if parts[0] != "work"
        || parts[4] != "material"
        || !valid_ref(parts[1], "", 64)
        || !valid_ref(parts[3], "", 64)
        || (kind == DatabaseTaskKind::Ocr && parts[2] != "pdf")
        || !matches!(
            parts[2],
            "docx" | "doc" | "wps" | "pdf" | "txt" | "mobi" | "epub" | "azw3"
        )
    {
        return Err(INVALID);
    }
    Ok(parts)
}

struct AssetNames<'a> {
    delivered: &'a str,
    original: Option<(&'a str, &'static str, &'a VisualRendition)>,
}

fn asset_names<'a>(
    material: &str,
    image: &'a DraftImage,
    result: &Value,
    args: &Value,
    read_handler: &str,
) -> Result<AssetNames<'a>, &'static str> {
    let block = args["image_block"]
        .as_u64()
        .filter(|block| *block > 0)
        .ok_or(IMAGE_INVALID)?;
    let (file, digest, media) = asset_identity(material, &image.relative_path)?;
    let (original, expected_ref) = match (
        &image.visual_rendition,
        image.source_relative_path.as_deref(),
        result.get("visual_rendition"),
    ) {
        (None, None, None) => (None, format!("database-image:{block}:{digest}")),
        (Some(rendition), Some(source_ref), Some(projected)) => {
            let pinned = serde_json::from_value::<VisualRendition>(projected.clone())
                .map_err(|_| IMAGE_INVALID)?;
            let (source_file, source_digest, source_media) = asset_identity(material, source_ref)?;
            if &pinned != rendition
                || source_digest != rendition.source_sha256
                || source_digest == digest
                || !valid_rendition(rendition, media)
            {
                return Err(IMAGE_INVALID);
            }
            (
                Some((source_file, source_media, rendition)),
                format!("database-image:{block}:{source_digest}:{digest}"),
            )
        }
        _ => return Err(IMAGE_INVALID),
    };
    let fields = [
        "operation",
        "mode",
        "block",
        "unit_id",
        "source_label",
        "block_in_unit",
        "role",
        "alt",
        "attachment_ref",
        "sha256",
        "visual_rendition",
    ];
    if digest != image.sha256
        || image.mime_type != media
        || !image.inline
        || !(1..=NATIVE_TASK_DRAFT_IMAGE_MAX_BYTES as u64).contains(&image.size_bytes)
        || image.attachment_ref != expected_ref
        || result["block"] != block
        || result["operation"] != read_handler
        || result["mode"] != "image"
        || result["attachment_ref"] != image.attachment_ref
        || result["sha256"] != digest
        || !result
            .as_object()
            .is_some_and(|row| row.keys().all(|key| fields.contains(&key.as_str())))
    {
        return Err(IMAGE_INVALID);
    }
    Ok(AssetNames {
        delivered: file,
        original,
    })
}

fn asset_identity<'a>(
    material: &str,
    relative: &'a str,
) -> Result<(&'a str, &'a str, &'static str), &'static str> {
    let file = relative
        .strip_prefix(material)
        .and_then(|suffix| suffix.strip_prefix("/assets/"))
        .ok_or(IMAGE_INVALID)?;
    let (digest, extension) = file.split_once('.').ok_or(IMAGE_INVALID)?;
    if !valid_ref(digest, "", 64) {
        return Err(IMAGE_INVALID);
    }
    let media = match extension {
        "png" => "image/png",
        "jpeg" | "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return Err(IMAGE_INVALID),
    };
    Ok((file, digest, media))
}

fn valid_rendition(rendition: &VisualRendition, mime: &str) -> bool {
    if !matches!(
        (rendition.method.as_str(), mime),
        ("scale_png", "image/png") | ("scale_jpeg", "image/jpeg")
    ) || !(1..=ORIGINAL_IMAGE_MAX_BYTES).contains(&rendition.source_size_bytes)
        || !(1..=8).contains(&rendition.orientation)
        || !(1..=RENDITION_MAX_DIMENSION).contains(&rendition.width)
        || !(1..=RENDITION_MAX_DIMENSION).contains(&rendition.height)
        || rendition.source_width == 0
        || rendition.source_height == 0
        || u64::from(rendition.source_width) * u64::from(rendition.source_height) > IMAGE_MAX_PIXELS
    {
        return false;
    }
    let (width, height) = if rendition.orientation >= 5 {
        (rendition.source_height, rendition.source_width)
    } else {
        (rendition.source_width, rendition.source_height)
    };
    if rendition.width > width || rendition.height > height {
        return false;
    }
    (u64::from(rendition.width) * u64::from(height))
        .abs_diff(u64::from(rendition.height) * u64::from(width))
        <= u64::from(width.max(height))
}

fn task_operation(payload: &mut Value) -> Result<TaskOperation, &'static str> {
    let task = payload.as_object_mut().ok_or(INVALID)?;
    if task
        .remove("schema_version")
        .as_ref()
        .and_then(Value::as_str)
        != Some("2.0")
    {
        return Err(INVALID);
    }
    let operation = match task.remove("operation").as_ref().and_then(Value::as_str) {
        Some("llm.task.submit") => TaskOperation::Submit,
        Some("llm.task.get") => TaskOperation::Get,
        Some("llm.task.cancel") => TaskOperation::Cancel,
        Some("llm.task.terminal-report.pull") => TaskOperation::TerminalReportPull,
        Some("llm.task.terminal-report.ack") => TaskOperation::TerminalReportAck,
        _ => return Err(INVALID),
    };
    match (operation, task.remove("task_port_ref")) {
        (TaskOperation::Submit, Some(port)) if port.as_str() == Some(MODULE_TASK_PORT_REF) => {}
        (TaskOperation::Submit, _) | (_, Some(_)) => return Err(INVALID),
        _ => {}
    }
    Ok(operation)
}

fn validate_submit_task(
    profile: &TaskProfile,
    external: &str,
    task: &Value,
) -> Result<(), &'static str> {
    if task["external_task_ref"].as_str() != Some(external)
        || task["caller_idempotency_key"].as_str() != Some(external)
        || task.get("task_type_id").is_some()
        || !task["business_input"]
            .as_object()
            .is_some_and(|input| input.len() == 1 && input.contains_key(profile.business_key))
        || task
            .get("asset_bindings")
            .is_some_and(|asset| asset.as_array().is_none_or(|list| !list.is_empty()))
    {
        return Err(INVALID);
    }
    Ok(())
}

fn validate_observation(
    op: TaskOperation,
    external: &str,
    task: &Value,
    proof: &TaskProof,
) -> Result<(), &'static str> {
    let exec = task.get("execution_ref").and_then(Value::as_str);
    match op {
        TaskOperation::Get | TaskOperation::Cancel
            if exec.is_some() && exec == proof.execution.as_deref() =>
        {
            if op == TaskOperation::Cancel
                && task["caller_idempotency_key"] != format!("database-slice-cancel-{external}")
            {
                return Err(INVALID);
            }
        }
        TaskOperation::TerminalReportPull
            if exec == proof.execution.as_deref()
                && task["limit"]
                    .as_u64()
                    .is_some_and(|limit| (1..=10).contains(&limit)) => {}
        TaskOperation::TerminalReportAck
            if proof.report.is_some()
                && task["report_ref"].as_str() == proof.report.as_deref()
                && task["caller_idempotency_key"] == format!("database-slice-ack-{external}")
                && matches!(task["disposition"].as_str(), Some("accepted" | "dropped"))
                && task.as_object().is_some_and(|object| {
                    object.keys().all(|key| {
                        [
                            "report_ref",
                            "caller_idempotency_key",
                            "disposition",
                            "reason",
                        ]
                        .contains(&key.as_str())
                    })
                })
                && task.get("reason").is_none_or(|reason| {
                    reason.is_null() || reason.as_str().is_some_and(|reason| reason.len() <= 256)
                }) => {}
        _ => return Err(INVALID),
    }
    Ok(())
}

fn validate_reply(value: &Value, op: TaskOperation) -> Result<(), &'static str> {
    if value["schema_version"] == "2.0"
        && value["operation"] == format!("{}.result", op.standard_operation())
    {
        Ok(())
    } else {
        Err(RECEIPT)
    }
}

fn bind_report(reply: &Value, external: &str, proof: &mut TaskProof) -> Result<(), &'static str> {
    let reports = reply["reports"].as_array().ok_or(RECEIPT)?;
    if reports.is_empty() {
        return Ok(());
    }
    let [report] = reports.as_slice() else {
        return Err(RECEIPT);
    };
    let execution = report["execution_ref"]
        .as_str()
        .filter(|value| valid_ref(value, "task:", 64))
        .ok_or(RECEIPT)?;
    let reference = report["report_ref"]
        .as_str()
        .filter(|value| valid_ref(value, "terminal-report:", 64))
        .ok_or(RECEIPT)?;
    if report["schema_version"] != "terminal-report.v1"
        || report["external_task_ref"] != external
        || report["task_port_ref"] != MODULE_TASK_PORT_REF
        || proof
            .execution
            .as_deref()
            .is_some_and(|expected| expected != execution)
        || proof
            .report
            .as_deref()
            .is_some_and(|expected| expected != reference)
    {
        return Err(RECEIPT);
    }
    proof.execution = Some(execution.to_owned());
    proof.report = Some(reference.to_owned());
    Ok(())
}

fn configured_for_chat(controls: &Value) -> bool {
    controls["schema_version"] == "2.0"
        && controls["operation"] == "llm.control.snapshot.result"
        && controls["model_settings"]["default_main_model_ref"]
            .as_str()
            .is_some_and(|selected| {
                controls["model_options"]["options"]
                    .as_array()
                    .is_some_and(|options| {
                        options.iter().any(|option| {
                            option["model_option_ref"] == selected
                                && option["selectable"] == true
                                && option["operations"]
                                    .as_array()
                                    .is_some_and(|ops| ops.iter().any(|op| op == "chat"))
                        })
                    })
            })
}

fn validate_declaration(profile: &TaskProfile, value: &Value) -> Result<(), &'static str> {
    let packages = value["packages"].as_array().ok_or(PREPARE)?;
    let [package] = packages.as_slice() else {
        return Err(PREPARE);
    };
    if value["schema_version"] != "1.0"
        || package["package_id"] != MODULE_ID
        || package["package_version"] != 1
    {
        return Err(PREPARE);
    }
    let tools = package["tools"].as_array().ok_or(PREPARE)?;
    let mut seen = BTreeSet::new();
    for tool in tools {
        let name = tool["handler_ref"]
            .as_str()
            .filter(|name| profile.tools.contains(name))
            .ok_or(PREPARE)?;
        if !seen.insert(name)
            || tool["host_operation"] != NATIVE_TASK_DRAFT_OPERATION
            || tool["name"] != name
            || tool["timeout_ms"] != DRAFT_CALL_WAIT.as_millis() as u64
        {
            return Err(PREPARE);
        }
    }
    if seen.len() != profile.tools.len() {
        return Err(PREPARE);
    }
    Ok(())
}

fn valid_ref(value: &str, prefix: &str, len: usize) -> bool {
    value.strip_prefix(prefix).is_some_and(|value| {
        value.len() == len
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn retired_generation_cannot_saturate_or_replay_database_tasks() {
        use crate::component_user_data::loan::tests::NativeFixture;
        use crate::llm_workbench::NativeSessionFixture;

        struct TestOwner;
        impl ModuleWorkbenchOwnerPort for TestOwner {
            fn authorize(
                &self,
                _: &AuthenticatedInterconnectScope,
                _: &ModuleWorkbenchDeclaration,
                _: &str,
                _: Option<&str>,
                _: Option<&str>,
            ) -> Result<(), &'static str> {
                Ok(())
            }

            fn capture_private_resources(
                &self,
                _: &AuthenticatedInterconnectScope,
                _: &str,
            ) -> Result<RuntimeResourceHoldings, &'static str> {
                Err(SCOPE)
            }
        }

        let actor = NativeFixture::new();
        let mut process = NativeSessionFixture::start(&actor.scope);
        let make_task = |process: &NativeSessionFixture, index: usize| {
            Arc::new(OriginalTask {
                scope: AuthorizedModuleWorkbenchScope::capture_readonly_input_test_scope(
                    &actor.identity,
                    process.session(),
                    MODULE_ID,
                    &format!("module-scope:database-{index}"),
                    Arc::new(TestOwner),
                ),
                proof: Mutex::default(),
            })
        };
        let ledger = SliceTaskAuthority::default();
        let id = |i: usize| format!("database_slice_{i:032x}");
        let limit = MAX_TASKS_WITH_UNCONFIRMED_STATE;
        for i in 0..limit {
            ledger
                .reserve_original(&id(i), &make_task(&process, i))
                .unwrap();
        }
        assert!(ledger.retire_interrupted(&actor.scope).unwrap().is_empty());
        assert_eq!(
            ledger.reserve_original(&id(limit), &make_task(&process, limit)),
            Err(CAPACITY)
        );
        let inflight = ledger.original.lock().unwrap()[&id(0)].clone();
        let old_runtime = inflight.scope.runtime_instance_ref().to_owned();
        process.restart();
        let next = make_task(&process, limit);
        let mut different = actor.scope.clone();
        different.epoch.push('0');
        assert_eq!(inflight.require_original(&different), Err(SCOPE));
        assert!(ledger.retire_interrupted(&different).unwrap().is_empty());
        assert_eq!(inflight.require_original(&actor.scope), Err(INTERRUPTED));
        assert_eq!(
            next.require_submit_runtime(&actor.scope, &old_runtime),
            Err(RUNTIME_CHANGED)
        );
        let saved = ledger.retire_interrupted(&actor.scope).unwrap();
        assert_eq!(saved.len(), limit - 1);
        assert!(!saved.contains_key(&id(0)));
        assert!(saved.values().all(|runtime| *runtime == old_runtime));
        assert!(inflight.proof.lock().unwrap().retired_at.is_none());
        drop(inflight);
        assert_eq!(
            ledger.retire_interrupted(&actor.scope).unwrap().len(),
            limit
        );
        assert_eq!(ledger.reserve_original(&id(0), &next), Err(UNKNOWN));
        ledger
            .reserve_original(&id(limit), &next)
            .expect("original manager retired");
        for i in 0..limit {
            let original = ledger.original.lock().unwrap()[&id(i)].clone();
            let proof = original.proof.lock().unwrap();
            assert!(!proof.acknowledged && proof.released.is_none());
        }
        for i in limit + 1..limit * 2 {
            ledger
                .reserve_original(&id(i), &make_task(&process, i))
                .unwrap();
        }
        assert_eq!(
            ledger.reserve_original(&id(limit * 2), &make_task(&process, limit * 2)),
            Err(CAPACITY)
        );
        process.restart();
        ledger.retire_interrupted(&actor.scope).unwrap();
        // A reply still held by the previous caller cannot be reclaimed.
        ledger
            .reserve_original(&id(limit * 2), &make_task(&process, limit * 2))
            .unwrap();
        let current = ledger.original.lock().unwrap();
        assert_eq!(current.len(), MAX_ORIGINAL_TASKS);
        assert!(Arc::ptr_eq(&current[&id(limit)], &next));
        assert!(next.proof.lock().unwrap().retired_at.is_none());
    }

    #[test]
    fn only_original_terminal_report_can_be_bound_and_acknowledged() {
        let external = format!("database_slice_{}", "a".repeat(32));
        let execution = format!("task:{}", "1".repeat(64));
        let report_ref = format!("terminal-report:{}", "2".repeat(64));
        let report = json!({"schema_version":"terminal-report.v1","external_task_ref":external,
            "task_port_ref":MODULE_TASK_PORT_REF,"execution_ref":execution,"report_ref":report_ref});
        let mut proof = TaskProof::default();
        let ack = json!({"report_ref": report_ref,"caller_idempotency_key":format!("database-slice-ack-{external}"),"disposition":"accepted"});
        assert!(
            validate_observation(TaskOperation::TerminalReportAck, &external, &ack, &proof)
                .is_err()
        );
        assert!(bind_report(&json!({"reports":[report]}), "other", &mut proof).is_err());
        assert_eq!(proof.execution, None);
        bind_report(&json!({"reports":[report]}), &external, &mut proof).unwrap();
        assert_eq!(proof.execution.as_deref(), Some(execution.as_str()));
        assert!(
            validate_observation(TaskOperation::TerminalReportAck, &external, &ack, &proof).is_ok()
        );
        assert!(
            validate_observation(
                TaskOperation::Get,
                &external,
                &json!({"execution_ref":"task:other"}),
                &proof
            )
            .is_err()
        );
    }

    #[test]
    fn draft_attachment_is_bound_to_material_block_and_digest() {
        let digest = "a".repeat(64);
        let material = format!("work/{digest}/docx/{}/material", "b".repeat(64));
        assert!(material_segments(&material, DatabaseTaskKind::Slice).is_ok());
        assert!(
            material_segments(&material.replace("docx", ".."), DatabaseTaskKind::Slice).is_err()
        );
        let mut image = DraftImage {
            attachment_ref: format!("database-image:13:{digest}"),
            relative_path: format!("{material}/assets/{digest}.png"),
            sha256: digest.clone(),
            mime_type: "image/png".into(),
            size_bytes: 42,
            inline: true,
            source_relative_path: None,
            visual_rendition: None,
        };
        let result = json!({"block":13,"operation":READ,"mode":"image","attachment_ref":image.attachment_ref,"sha256":digest});
        assert!(asset_names(&material, &image, &result, &json!({"image_block":13}), READ).is_ok());
        assert!(asset_names(&material, &image, &result, &json!({"image_block":14}), READ).is_err());
        image.relative_path = format!("{material}/assets/../{digest}.png");
        assert!(asset_names(&material, &image, &result, &json!({"image_block":13}), READ).is_err());
    }

    #[test]
    fn rendition_pin_preserves_both_visual_and_original_digests() {
        let digest = "a".repeat(64);
        let visual = "b".repeat(64);
        let material = format!("work/{digest}/docx/{}/material", "c".repeat(64));
        let rendition = json!({"source_sha256":digest,"source_size_bytes":2_000_000,
            "source_width":1200,"source_height":1800,"orientation":6,"width":1500,"height":1000,"method":"scale_jpeg"});
        let result = json!({"block":3,"operation":READ,"mode":"image","attachment_ref":format!("database-image:3:{digest}:{visual}"),
            "sha256":visual,"visual_rendition":rendition});
        let mut image: DraftImage = serde_json::from_value(json!({"attachment_ref":result["attachment_ref"],
            "relative_path":format!("{material}/assets/{visual}.jpg"),"sha256":visual,"mime_type":"image/jpeg",
            "size_bytes":420_000,"inline":true,"source_relative_path":format!("{material}/assets/{digest}.jpg"),
            "visual_rendition":rendition})).unwrap();
        assert!(
            asset_names(&material, &image, &result, &json!({"image_block":3}), READ)
                .unwrap()
                .original
                .is_some()
        );
        image.source_relative_path = Some(format!("{material}/assets/{visual}.jpg"));
        assert!(asset_names(&material, &image, &result, &json!({"image_block":3}), READ).is_err());
        image.source_relative_path = Some(format!("{material}/assets/{digest}.jpg"));
        image.visual_rendition.as_mut().unwrap().width = 4000;
        assert!(asset_names(&material, &image, &result, &json!({"image_block":3}), READ).is_err());
    }

    #[test]
    fn ocr_task_profile_rejects_slice_tools_and_non_pdf_material() {
        let external = format!("database_ocr_{}", "a".repeat(32));
        let kind = DatabaseTaskKind::from_external(&external).unwrap();
        assert_eq!(kind, DatabaseTaskKind::Ocr);
        assert!(DatabaseTaskKind::from_external(&format!("{external}a")).is_err());
        assert!(
            DatabaseTaskKind::from_external(&format!("database_ocr_{}", "A".repeat(32))).is_err()
        );
        let profile = kind.profile();
        assert_eq!(profile.task_type, "yichen.resource_database.ocr");
        assert_eq!(profile.declaration_command, "database_ocr_declaration");
        let pdf = format!("work/{}/pdf/{}/material", "a".repeat(64), "b".repeat(64));
        let docx = pdf.replace("/pdf/", "/docx/");
        assert!(material_segments(&pdf, kind).is_ok());
        assert!(material_segments(&docx, kind).is_err());
        assert!(material_segments(&docx, DatabaseTaskKind::Slice).is_ok());

        let mut payload = json!({"external_task_ref":external, "caller_idempotency_key":external,
            "business_input":{"resource_database_ocr": {}}});
        assert!(validate_submit_task(profile, &external, &payload).is_ok());
        assert!(
            validate_submit_task(DatabaseTaskKind::Slice.profile(), &external, &payload).is_err()
        );
        payload["business_input"]["resource_database_slice"] = json!({});
        assert!(validate_submit_task(profile, &external, &payload).is_err());

        let tool = |name: &str| {
            json!({"name":name,"handler_ref":name,
            "host_operation":NATIVE_TASK_DRAFT_OPERATION,"timeout_ms":8000})
        };
        let mut declaration = json!({"schema_version":"1.0", "packages":[{
            "package_id":MODULE_ID,"package_version":1,"tools":[tool(OCR_READ),tool(OCR_RECORD)]
        }]});
        assert!(validate_declaration(profile, &declaration).is_ok());
        assert!(validate_declaration(DatabaseTaskKind::Slice.profile(), &declaration).is_err());
        declaration["packages"][0]["tools"][1] = tool(READ);
        assert!(validate_declaration(profile, &declaration).is_err());
    }

    #[test]
    fn ocr_page_attachment_requires_single_page_and_original_operation() {
        let digest = "c".repeat(64);
        let material = format!("work/{digest}/pdf/{}/material", "d".repeat(64));
        let args = json!({"mode":"image","image_block":3});
        assert!(is_ocr_image_request(&args));
        assert!(!is_ocr_image_request(
            &json!({"mode":"image","image_block":[3,4]})
        ));
        assert!(!is_ocr_image_request(
            &json!({"mode":"image","image_block":3,"file":"other.pdf"})
        ));
        assert!(!is_ocr_image_request(
            &json!({"mode":"material","image_block":3})
        ));
        assert!(!is_ocr_image_request(
            &json!({"mode":"image","image_block":0})
        ));
        let image = DraftImage {
            attachment_ref: format!("database-image:3:{digest}"),
            relative_path: format!("{material}/assets/{digest}.png"),
            sha256: digest.clone(),
            mime_type: "image/png".into(),
            size_bytes: 42,
            inline: true,
            source_relative_path: None,
            visual_rendition: None,
        };
        let mut result = json!({"block":3,"operation":OCR_READ,"mode":"image",
            "attachment_ref":image.attachment_ref,"sha256":digest});
        assert!(asset_names(&material, &image, &result, &args, OCR_READ).is_ok());
        assert!(asset_names(&material, &image, &result, &args, READ).is_err());
        result["block"] = json!(4);
        assert!(asset_names(&material, &image, &result, &args, OCR_READ).is_err());
    }

    #[test]
    fn vision_input_dimensions_come_from_the_image_bytes() {
        let pixels =
            image::RgbImage::from_fn(7, 5, |x, y| image::Rgb([x as u8 * 15, y as u8 * 20, 170]));
        let mut encoded = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(pixels)
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        assert_eq!(dimensions(encoded.get_ref(), "image/png"), Ok((7, 5)));
        assert!(dimensions(encoded.get_ref(), "image/jpeg").is_err());
        assert!(dimensions(b"caption not pixels", "image/png").is_err());
    }
}
