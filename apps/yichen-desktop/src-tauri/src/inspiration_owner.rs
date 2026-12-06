use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tauri::{Manager, State, Webview};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope, ComponentInstanceRecord, ComponentViewBinding, TraceContext};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::component_host::DesktopComponentState;
use crate::component_instance_persistence::{ComponentInstanceMetadataStore, activation_unsafe_entry};
use crate::ipc::random_hex;
use crate::llm_workbench::{DesktopLlmWorkbenchState, NativeWorkbenchSession, WORKBENCH_TASK_INTERRUPTED as INTERRUPTED};

pub(crate) const COMPONENT_ID: &str = "yichen.inspiration_generator";
pub(crate) const SURFACE_ID: &str = "yichen.inspiration_generator.surface.main";
pub(crate) const TASK_TYPE: &str = "yichen.inspiration_generator.generate";
const SESSION_SCHEMA_VERSION: u16 = 1;
const MAX_RESULT_BYTES: usize = 4 * 1024 * 1024;
const MAX_DRAFT_BYTES: usize = 1024 * 1024;
const MAX_SNAPSHOT_METADATA_BYTES: usize = 1024 * 1024;
const MAX_FILE_BYTES: usize = MAX_DRAFT_BYTES + MAX_RESULT_BYTES + MAX_SNAPSHOT_METADATA_BYTES + 32 * 1024;
const MAX_REVISION: u64 = 9_007_199_254_740_991;
const INVALID: &str = "inspiration.session_invalid";
const UNAVAILABLE: &str = "inspiration.owner_unavailable";
const CONFLICT: &str = "inspiration.revision_conflict";
const DENIED: &str = "inspiration.execution_not_owned";
const ORIGIN_UNVERIFIED: &str = "inspiration.task_origin_unverified";

#[derive(Default)]
pub(crate) struct DesktopInspirationOwner {
    inner: Mutex<OwnerState>,
}

#[derive(Default)]
struct OwnerState {
    renderer_generation: u64,
    claims: BTreeMap<String, String>,
    observed_reports: BTreeMap<String, ReportObserved>,
    projections: BTreeMap<String, InstalledProjection>,
    permits: BTreeMap<String, ProjectionPermit>,
    delivered_notices: VecDeque<(String, String)>,
}

struct ProjectionPermit { handle: String, issued: Instant }

pub(crate) struct ProjectionUse {
    mapping: InstalledMapping,
    instance_id: String,
    projection_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskPluginObservation {
    pub(crate) link: Value,
    pub(crate) effect_id: String,
    pub(crate) phase: String,
    pub(crate) outcome: String,
    pub(crate) notices: Vec<TaskPluginNotice>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskPluginNotice {
    plugin_id: String,
    plugin_version: String,
    package_digest: String,
    hook_id: String,
    label: String,
}

impl TaskPluginObservation {
    pub(crate) fn valid(&self) -> bool {
        let outcome = match self.phase.as_str() {
            "after_tool" => matches!(self.outcome.as_str(), "succeeded" | "failed"),
            "after_turn" => matches!(self.outcome.as_str(), "completed" | "failed" | "interrupted"),
            _ => false,
        };
        outcome && self.effect_id.len() == 64 && lowercase_hex(&self.effect_id)
            && (1..=8).contains(&self.notices.len()) && self.notices.iter().all(|notice| {
                self.link["plugin_id"].as_str() == Some(&notice.plugin_id)
                    && self.link["package_digest"].as_str() == Some(&notice.package_digest)
                    && notice.hook_id.len() <= 128 && notice.hook_id.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                    && notice.hook_id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.-".contains(&byte))
                    && !notice.plugin_version.is_empty() && notice.plugin_version.len() <= 64
                    && !notice.label.is_empty() && notice.label.len() <= 512
                    && !notice.label.chars().any(|ch| ch.is_control() || matches!(ch, '<' | '>'))
            })
    }
}

impl ProjectionUse {
    pub(crate) fn task_link(&self, scope: &crate::auth::AuthenticatedInterconnectScope) -> Value {
        serde_json::json!({"plugin_id": self.mapping.plugin_id, "installation_id": self.mapping.installation_id,
            "package_digest": self.mapping.package_digest, "activation_id": self.mapping.activation_id,
            "dependency_stamp": self.mapping.dependency_stamp,
            "page_id": self.mapping.page_id, "component_id": self.mapping.component_id,
            "surface_id": self.mapping.surface_id, "instance_id": self.instance_id,
            "projection_id": self.projection_id, "owner_person_id": scope.native.owner_person_id,
            "subject_id": scope.native.native_principal_id, "workspace_id": scope.native.personal_workspace_id,
            "identity_epoch": scope.epoch})
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InstalledMapping {
    plugin_id: String,
    installation_id: String,
    package_digest: String,
    activation_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    dependency_stamp: String,
    page_id: String,
    component_id: String,
    surface_id: String,
    requested_instance: Option<String>,
}

#[derive(Clone)]
pub(crate) struct InstalledProjection {
    mapping: InstalledMapping,
    identity_epoch: String,
    person_id: String,
    workspace_id: String,
    renderer_generation: u64,
    activation_generation: u64,
    pub(crate) binding: ComponentViewBinding,
}

impl InstalledMapping {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.dependency_stamp.len() != 64 || !lowercase_hex(&self.dependency_stamp) { return Err(INVALID); }
        self.validate_stored()
    }

    fn validate_stored(&self) -> Result<(), &'static str> {
        if self.component_id != COMPONENT_ID || self.surface_id != SURFACE_ID
            || [self.plugin_id.as_str(), self.installation_id.as_str(), self.activation_id.as_str(), self.page_id.as_str()]
                .iter().any(|value| value.is_empty() || value.len() > 128 || !value.is_ascii())
            || self.package_digest.len() != 64 || !lowercase_hex(&self.package_digest)
            || !self.dependency_stamp.is_empty() && (self.dependency_stamp.len() != 64 || !lowercase_hex(&self.dependency_stamp))
            || self.requested_instance.as_deref().is_some_and(|value| !plain_id(value))
        { return Err(INVALID); }
        Ok(())
    }

    pub(crate) fn instance(&self) -> Option<&str> { self.requested_instance.as_deref() }
}

struct ReportObserved {
    report_ref: String,
    execution_ref: String,
    origin: CurrentTaskOrigin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskOrigin {
    worker: String,
    identity_digest: String,
}

impl TaskOrigin {
    fn valid(&self) -> bool {
        valid_key(&self.worker) && self.identity_digest.len() == 64 && lowercase_hex(&self.identity_digest)
    }
}

#[derive(Clone)]
pub(crate) struct CurrentTaskOrigin {
    binding: TaskOrigin,
    session: NativeWorkbenchSession,
}

impl CurrentTaskOrigin {
    pub(crate) fn capture(workbench: &DesktopLlmWorkbenchState, scope: &AuthenticatedInterconnectScope,
        trace: &TraceContext) -> Result<Self, &'static str> {
        let session = workbench.runtime_bridge().capture_native_session(scope, trace).map_err(|error| {
            if error.code == "llm.workbench.identity_changed" { "llm.workbench.identity_changed" }
            else { "llm.workbench.runtime_unavailable" }
        })?;
        Self::new(scope, session)
    }

    fn new(scope: &AuthenticatedInterconnectScope, session: NativeWorkbenchSession) -> Result<Self, &'static str> {
        if !session.matches_owner(scope) { return Err("llm.workbench.identity_changed"); }
        session.require_current()?;
        let native = &scope.native;
        let mut digest = Sha256::new();
        digest.update(b"yichen.inspiration.task-identity.v1\0");
        for value in [&scope.epoch, &native.owner_person_id, &native.personal_workspace_id,
            &native.native_principal_id, &native.device_id] {
            digest.update((value.len() as u64).to_le_bytes());
            digest.update(value.as_bytes());
        }
        let binding = TaskOrigin { worker: session.runtime_instance_ref().to_owned(), identity_digest: hex::encode(digest.finalize()) };
        if !binding.valid() { return Err(INVALID); }
        Ok(Self { binding, session })
    }

    pub(crate) fn session(&self) -> &NativeWorkbenchSession { &self.session }

    fn unconfirmed_reason(&self, original: Option<&TaskOrigin>) -> Result<Option<UnconfirmedReason>, &'static str> {
        self.session.require_current()?;
        let Some(original) = original else { return Ok(Some(UnconfirmedReason::OriginUnverified)); };
        if original.worker != self.binding.worker { return Ok(Some(UnconfirmedReason::WorkerReplaced)); }
        if original.identity_digest != self.binding.identity_digest { return Err("llm.workbench.identity_changed"); }
        Ok(None)
    }

    fn require_bound(&self, original: Option<&TaskOrigin>) -> Result<(), &'static str> {
        match self.unconfirmed_reason(original)? {
            None => Ok(()),
            Some(UnconfirmedReason::WorkerReplaced) => Err(INTERRUPTED),
            Some(UnconfirmedReason::OriginUnverified) => Err(ORIGIN_UNVERIFIED),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InspirationSessionDocument {
    schema_version: u16,
    person_id: String,
    workspace_id: String,
    instance_id: String,
    component_id: String,
    component_version: String,
    pub(crate) revision: u64,
    pub(crate) draft_revision: u64,
    pub(crate) result_revision: u64,
    pub(crate) draft: Option<Value>,
    pub(crate) result: Option<Value>,
    pub(crate) pending: Option<Attempt>,
    pub(crate) last_ack: Option<ReportAck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_unconfirmed: Option<UnconfirmedTask>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Attempt {
    pub(crate) caller_key: String,
    activation_generation: u64,
    projection_mapping: Option<InstalledMapping>,
    pub(crate) execution_ref: Option<String>,
    pub(crate) started: bool,
    pub(crate) rejected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<TaskOrigin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReportAck {
    pub(crate) report_ref: String,
    pub(crate) caller_key: String,
    pub(crate) disposition: ReportDisposition,
    pub(crate) reason: Option<String>,
    execution_ref: String,
    pub(crate) confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<TaskOrigin>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum UnconfirmedReason { WorkerReplaced, OriginUnverified }

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UnconfirmedTask {
    caller_key: String,
    execution_ref: Option<String>,
    report_ref: Option<String>,
    reason: UnconfirmedReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReportDisposition { Accepted, Dropped }

impl ReportDisposition {
    fn as_str(self) -> &'static str {
        match self { Self::Accepted => "accepted", Self::Dropped => "dropped" }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DocumentMutation {
    Draft { expected_draft_revision: u64, draft: Value },
    Begin { expected_result_revision: u64, expected_draft_revision: u64, caller_key: String, result: Value },
    Failed { expected_result_revision: u64, caller_key: String, result: Value },
    Save { expected_result_revision: u64, result: Value },
    Consume { expected_result_revision: u64, execution_ref: String, report_ref: String, disposition: ReportDisposition,
        reason: Option<String>, result: Value },
}

pub(crate) struct ClaimedSession {
    pub(crate) claim: String,
    pub(crate) document: InspirationSessionDocument,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InspirationSessionRequest {
    instance_id: String,
    action: SessionAction,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum SessionAction {
    Read,
    Claim { projection: Option<String> },
    Release { claim: String },
    Recover { claim: String },
    Mutate { claim: String, mutation: DocumentMutation, projection_proof: Option<String> },
}

#[tauri::command]
pub(crate) fn inspiration_session(
    caller: Webview,
    identity: State<'_, DesktopIdentityState>,
    components: State<'_, DesktopComponentState>,
    workbench: State<'_, DesktopLlmWorkbenchState>,
    request: CommandEnvelope<InspirationSessionRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    if !crate::ipc_caller::is_main_renderer(&caller) { return Err(DENIED); }
    request.validate().map_err(|_| INVALID)?;
    if request.command != "component.inspiration.session" { return Err(INVALID); }
    let trace = request.trace.child(random_hex(8)?).map_err(|_| INVALID)?;
    let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    let owner = components.inspiration_owner();
    let generation = owner.renderer_generation()?;
    let for_new_work = matches!(&request.payload.action,
        SessionAction::Mutate { mutation: DocumentMutation::Draft { .. } | DocumentMutation::Begin { .. }, .. });
    let value = components.with_inspiration_instance(&scope, &request.payload.instance_id, for_new_work, |storage, instance| {
        identity.check_interconnect_scope(&scope)?;
        let enter_commit = || identity.enter_interconnect_commit(&scope);
        match request.payload.action {
            SessionAction::Read => Ok(owner.read(storage, instance)?.renderer_view()),
            SessionAction::Claim { projection } => {
                if let Some(projection) = projection {
                    let activation = components.inspiration_activation(&scope.native.owner_person_id)?;
                    let bound = owner.projection(&scope, &projection, activation)?;
                    if bound.binding.instance_id != instance.instance_id { return Err(DENIED); }
                }
                let owned = owner.claim(storage, instance, generation)?;
                Ok(serde_json::json!({"claim": owned.claim, "document": owned.document.renderer_view()}))
            },
            SessionAction::Release { claim } => { owner.release(instance, &claim)?; Ok(Value::Null) }
            SessionAction::Recover { claim } => {
                Ok(owner.recover(storage, instance, &claim, || CurrentTaskOrigin::capture(&workbench, &scope, &trace),
                    enter_commit)?.renderer_view())
            }
            SessionAction::Mutate { claim, mutation, projection_proof } => {
                let activation = if for_new_work {
                    Some(components.inspiration_activation(&scope.native.owner_person_id)?)
                } else { None };
                let view = projection_proof.as_deref().map(|proof|
                    owner.consume_projection_proof(&scope, &instance.instance_id, activation.ok_or(DENIED)?, proof)
                ).transpose()?;
                Ok(owner.mutate(storage, instance, &claim, mutation, activation, view.as_ref(), &scope, enter_commit)?.renderer_view())
            },
        }
    })?;
    identity.check_interconnect_scope(&scope)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, value).map_err(|_| INVALID)
}

pub(crate) fn main_renderer_started<R: tauri::Runtime>(caller: &Webview<R>) {
    if crate::ipc_caller::is_main_renderer(caller)
        && let Some(components) = caller.app_handle().try_state::<DesktopComponentState>()
    {
        components.inspiration_owner().renderer_started();
    }
}

impl DesktopInspirationOwner {
    pub(crate) fn renderer_started(&self) {
        if let Ok(mut state) = self.inner.lock() {
            state.renderer_generation = state.renderer_generation.saturating_add(1);
            state.claims.clear();
            state.observed_reports.clear();
            state.projections.clear();
            state.permits.clear();
            state.delivered_notices.clear();
        }
    }

    pub(crate) fn publish_projection(&self, scope: &crate::auth::AuthenticatedInterconnectScope, mapping: InstalledMapping,
        activation_generation: u64, binding: ComponentViewBinding,
    ) -> Result<String, &'static str> {
        mapping.validate()?;
        let mut state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        state.projections.retain(|_, entry| entry.identity_epoch == scope.epoch);
        if state.projections.len() >= 16 { return Err("inspiration.projection_capacity"); }
        let handle = random_hex(24)?;
        let renderer_generation = state.renderer_generation;
        state.projections.insert(handle.clone(), InstalledProjection {
            mapping, identity_epoch: scope.epoch.clone(), person_id: scope.native.owner_person_id.clone(),
            workspace_id: scope.native.personal_workspace_id.clone(), renderer_generation, activation_generation, binding,
        });
        Ok(handle)
    }

    pub(crate) fn projection(&self, scope: &crate::auth::AuthenticatedInterconnectScope, handle: &str,
        activation_generation: u64,
    ) -> Result<InstalledProjection, &'static str> {
        let state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        let stored = state.projections.get(handle).filter(|issue| issue.identity_epoch == scope.epoch
            && issue.person_id == scope.native.owner_person_id && issue.workspace_id == scope.native.personal_workspace_id
            && issue.renderer_generation == state.renderer_generation && issue.activation_generation == activation_generation)
            .ok_or(DENIED)?;
        Ok(stored.clone())
    }

    pub(crate) fn projection_task_current(&self, scope: &crate::auth::AuthenticatedInterconnectScope,
        link: &Value, activation_generation: u64,
    ) -> bool {
        let Some(handle) = link["projection_id"].as_str() else { return false; };
        self.projection(scope, handle, activation_generation).is_ok_and(|entry| {
            ProjectionUse { mapping: entry.mapping, instance_id: entry.binding.instance_id, projection_id: handle.to_owned() }.task_link(scope) == *link
        })
    }

    pub(crate) fn admit_plugin_notice(&self, scope: &crate::auth::AuthenticatedInterconnectScope,
        observation: &TaskPluginObservation, activation_generation: u64,
    ) -> bool {
        if !observation.valid() || !self.projection_task_current(scope, &observation.link, activation_generation) {
            return false;
        }
        let Some(handle) = observation.link["projection_id"].as_str() else { return false; };
        let Ok(mut state) = self.inner.try_lock() else { return false; };
        if !state.projections.contains_key(handle) { return false; }
        let key = (handle.to_owned(), observation.effect_id.clone());
        if state.delivered_notices.contains(&key) { return false; }
        if state.delivered_notices.len() == 128 { state.delivered_notices.pop_front(); }
        state.delivered_notices.push_back(key);
        true
    }

    pub(crate) fn release_projection(&self, scope: &crate::auth::AuthenticatedInterconnectScope, handle: &str)
        -> Result<Option<InstalledProjection>, &'static str> {
        let mut state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        if let Some(stored) = state.projections.get(handle)
            && (stored.identity_epoch != scope.epoch || stored.person_id != scope.native.owner_person_id
                || stored.workspace_id != scope.native.personal_workspace_id)
        { return Err(DENIED); }
        let released = state.projections.remove(handle);
        state.permits.retain(|_, permit| permit.handle != handle);
        Ok(released.filter(|entry| !state.projections.values().any(|active| active.binding.binding_id == entry.binding.binding_id)))
    }

    pub(crate) fn check_mapping(&self, scope: &crate::auth::AuthenticatedInterconnectScope, handle: &str,
        activation_generation: u64, mapping: &InstalledMapping, issue_proof: bool,
    ) -> Result<Option<String>, &'static str> {
        let current = self.projection(scope, handle, activation_generation)?;
        if current.mapping != *mapping { return Err(DENIED); }
        if !issue_proof { return Ok(None); }
        let mut state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        if !state.projections.contains_key(handle) { return Err(DENIED); }
        const PERMIT_TTL: Duration = Duration::from_secs(2);
        state.permits.retain(|_, permit| permit.issued.elapsed() <= PERMIT_TTL);
        if state.permits.len() >= 32 { return Err(DENIED); }
        let proof = random_hex(24)?;
        state.permits.insert(proof.clone(), ProjectionPermit { handle: handle.to_owned(), issued: Instant::now() });
        Ok(Some(proof))
    }

    pub(crate) fn consume_projection_proof(&self, scope: &crate::auth::AuthenticatedInterconnectScope,
        instance_id: &str, activation_generation: u64, proof: &str,
    ) -> Result<ProjectionUse, &'static str> {
        let permit = self.inner.lock().map_err(|_| UNAVAILABLE)?.permits.remove(proof).ok_or(DENIED)?;
        if permit.issued.elapsed() > Duration::from_secs(2) { return Err(DENIED); }
        let entry = self.projection(scope, &permit.handle, activation_generation)?;
        if entry.binding.instance_id != instance_id { return Err(DENIED); }
        Ok(ProjectionUse { mapping: entry.mapping, instance_id: entry.binding.instance_id, projection_id: permit.handle })
    }

    pub(crate) fn renderer_generation(&self) -> Result<u64, &'static str> {
        Ok(self.inner.lock().map_err(|_| UNAVAILABLE)?.renderer_generation)
    }

    pub(crate) fn claim(&self, storage: &ComponentInstanceMetadataStore, instance: &ComponentInstanceRecord,
        renderer_generation: u64) -> Result<ClaimedSession, &'static str> {
        let mut state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        if state.renderer_generation != renderer_generation || renderer_generation == u64::MAX {
            return Err(DENIED);
        }
        if state.claims.contains_key(&instance.instance_id) {
            return Err("inspiration.execution_already_owned");
        }
        let document = read_document(storage, instance)?;
        let claim = random_hex(24)?;
        state.claims.insert(instance.instance_id.clone(), claim.clone());
        Ok(ClaimedSession { claim, document })
    }

    pub(crate) fn release(&self, instance: &ComponentInstanceRecord, claim: &str) -> Result<(), &'static str> {
        let mut state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        require_claim(&state, instance, claim)?;
        state.claims.remove(&instance.instance_id);
        Ok(())
    }

    pub(crate) fn read(&self, storage: &ComponentInstanceMetadataStore, instance: &ComponentInstanceRecord)
        -> Result<InspirationSessionDocument, &'static str> {
        let _guard = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        read_document(storage, instance)
    }

    pub(crate) fn recover<G>(&self, storage: &ComponentInstanceMetadataStore, instance: &ComponentInstanceRecord,
        claim: &str, capture_current: impl FnOnce() -> Result<CurrentTaskOrigin, &'static str>,
        enter_commit: impl FnOnce() -> Result<G, &'static str>,
    ) -> Result<InspirationSessionDocument, &'static str> {
        let mut state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        require_claim(&state, instance, claim)?;
        let mut document = read_document(storage, instance)?;
        let pending = document.pending.as_ref().filter(|attempt| attempt.started && !attempt.rejected);
        let ack = document.last_ack.as_ref().filter(|ack| !ack.confirmed);
        let original = match (pending, ack) {
            (Some(attempt), None) => attempt.origin.as_ref(),
            (None, Some(ack)) => ack.origin.as_ref(),
            (None, None) => return Ok(document),
            _ => return Err(INVALID),
        };
        // Only the active native worker can establish continuity or replacement. A missing
        // worker or ambiguous transport error must leave the original responsibility intact.
        let current = capture_current()?;
        let Some(reason) = current.unconfirmed_reason(original)? else { return Ok(document); };
        document.last_unconfirmed = if let Some(ack) = document.last_ack.take_if(|ack| !ack.confirmed) {
            Some(UnconfirmedTask { caller_key: ack.caller_key, execution_ref: Some(ack.execution_ref),
                report_ref: Some(ack.report_ref), reason })
        } else {
            let attempt = document.pending.take().ok_or(DENIED)?;
            Some(UnconfirmedTask { caller_key: attempt.caller_key, execution_ref: attempt.execution_ref,
                report_ref: None, reason })
        };
        document.revision = increment(document.revision)?;
        write_document(storage, instance, &document, || { current.session.require_current()?; enter_commit() })?;
        state.observed_reports.remove(&instance.instance_id);
        Ok(document)
    }

    pub(crate) fn mutate<G>(
        &self, storage: &ComponentInstanceMetadataStore, instance: &ComponentInstanceRecord,
        claim: &str, mutation: DocumentMutation, activation_generation: Option<u64>, view: Option<&ProjectionUse>,
        scope: &AuthenticatedInterconnectScope,
        enter_commit: impl FnOnce() -> Result<G, &'static str>,
    ) -> Result<InspirationSessionDocument, &'static str> {
        let state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        require_claim(&state, instance, claim)?;
        let mut document = read_document(storage, instance)?;
        let mut settling_session = None;
        match mutation {
            DocumentMutation::Draft { expected_draft_revision, draft } => {
                expect_revision(document.draft_revision, expected_draft_revision)?;
                validate_draft(&draft)?;
                document.draft = Some(draft);
                document.draft_revision = increment(document.draft_revision)?;
            }
            DocumentMutation::Begin { expected_result_revision, expected_draft_revision, caller_key, result } => {
                expect_revision(document.result_revision, expected_result_revision)?;
                expect_revision(document.draft_revision, expected_draft_revision)?;
                require_idle(&document)?;
                if !valid_key(&caller_key) { return Err(INVALID); }
                if document.last_unconfirmed.as_ref().is_some_and(|history|
                    history.report_ref.is_none() && history.caller_key == caller_key) {
                    return Err(DENIED);
                }
                validate_result(&result)?;
                document.result = Some(result);
                document.result_revision = increment(document.result_revision)?;
                document.pending = Some(Attempt { caller_key, activation_generation: activation_generation.ok_or(DENIED)?,
                    projection_mapping: view.map(|entry| entry.mapping.clone()),
                    execution_ref: None, started: false, rejected: false, origin: None });
            }
            DocumentMutation::Failed { expected_result_revision, caller_key, result } => {
                expect_revision(document.result_revision, expected_result_revision)?;
                let pending = document.pending.as_ref().ok_or(DENIED)?;
                if pending.caller_key != caller_key || pending.started && !pending.rejected { return Err(DENIED); }
                validate_result(&result)?;
                document.pending = None;
                document.result = Some(result);
                document.result_revision = increment(document.result_revision)?;
            }
            DocumentMutation::Save { expected_result_revision, result } => {
                expect_revision(document.result_revision, expected_result_revision)?;
                require_idle(&document)?;
                validate_result(&result)?;
                document.result = Some(result);
                document.result_revision = increment(document.result_revision)?;
            }
            DocumentMutation::Consume { expected_result_revision, execution_ref, report_ref, disposition, reason, result } => {
                expect_revision(document.result_revision, expected_result_revision)?;
                let pending = document.pending.as_ref().ok_or(DENIED)?;
                let observation = state.observed_reports.get(&instance.instance_id).ok_or(DENIED)?;
                if pending.execution_ref.as_deref() != Some(&execution_ref)
                    || observation.execution_ref != execution_ref || observation.report_ref != report_ref
                    || !valid_ack_reason(disposition, reason.as_deref())
                    || !valid_key(&report_ref)
                { return Err(DENIED); }
                if !observation.origin.session.matches_owner(scope) { return Err("llm.workbench.identity_changed"); }
                observation.origin.require_bound(pending.origin.as_ref())?;
                settling_session = Some(&observation.origin.session);
                validate_result(&result)?;
                let start = report_ref.len().saturating_sub(64);
                document.last_ack = Some(ReportAck {
                    caller_key: format!("ack:{}", &report_ref[start..]),
                    execution_ref, report_ref, disposition, reason, confirmed: false,
                    origin: pending.origin.clone(),
                });
                document.pending = None;
                document.result = Some(result);
                document.result_revision = increment(document.result_revision)?;
            }
        }
        document.revision = increment(document.revision)?;
        write_document(storage, instance, &document, || {
            if let Some(session) = settling_session { session.require_current()?; }
            enter_commit()
        })?;
        Ok(document)
    }

    /// Consume the one previously persisted attempt before actual Task dispatch.
    pub(crate) fn start_submit<G>(&self, storage: &ComponentInstanceMetadataStore, instance: &ComponentInstanceRecord,
        claim: &str, caller_key: &str, external_ref: Option<&str>, activation_generation: u64, view: Option<&ProjectionUse>,
        origin: &CurrentTaskOrigin,
        enter_commit: impl FnOnce() -> Result<G, &'static str>,
    ) -> Result<(), &'static str> {
        let state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        require_claim(&state, instance, claim)?;
        let mut document = read_document(storage, instance)?;
        let pending = document.pending.as_mut().ok_or(DENIED)?;
        if pending.caller_key != caller_key || pending.started || pending.rejected || external_ref != Some(caller_key)
            || pending.activation_generation != activation_generation
            || pending.projection_mapping.as_ref() != view.map(|entry| &entry.mapping) {
            return Err(DENIED);
        }
        pending.started = true;
        pending.origin = Some(origin.binding.clone());
        document.revision = increment(document.revision)?;
        write_document(storage, instance, &document, || { origin.session.require_current()?; enter_commit() })
    }

    pub(crate) fn observe_admission<G>(&self, storage: &ComponentInstanceMetadataStore, instance: &ComponentInstanceRecord,
        caller_key: &str, execution_ref: Option<&str>, definitely_no_task: bool, origin: &CurrentTaskOrigin,
        enter_commit: impl FnOnce() -> Result<G, &'static str>,
    ) -> Result<InspirationSessionDocument, &'static str> {
        let _guard = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        let mut document = read_document(storage, instance)?;
        let pending = document.pending.as_mut().ok_or(DENIED)?;
        if pending.caller_key != caller_key || !pending.started { return Err(DENIED); }
        origin.require_bound(pending.origin.as_ref())?;
        if let Some(execution_ref) = execution_ref {
            if !valid_execution_ref(execution_ref) || pending.rejected { return Err(INVALID); }
            if let Some(previous) = &pending.execution_ref {
                return if previous == execution_ref { Ok(document) } else { Err(CONFLICT) };
            }
            pending.execution_ref = Some(execution_ref.to_owned());
        } else if definitely_no_task && pending.execution_ref.is_none() && !pending.rejected {
            pending.rejected = true;
        } else {
            return Ok(document);
        }
        document.revision = increment(document.revision)?;
        write_document(storage, instance, &document, || { origin.session.require_current()?; enter_commit() })?;
        Ok(document)
    }

    pub(crate) fn observe_report(&self, storage: &ComponentInstanceMetadataStore, instance: &ComponentInstanceRecord,
        execution_ref: &str, report_ref: &str, origin: &CurrentTaskOrigin,
    ) -> Result<(), &'static str> {
        let mut state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        let document = read_document(storage, instance)?;
        if !valid_key(report_ref) { return Err(DENIED); }
        document.require_execution(execution_ref, origin)?;
        if let Some(evidence) = state.observed_reports.get(&instance.instance_id)
            && evidence.execution_ref == execution_ref && evidence.report_ref != report_ref
        { return Err(CONFLICT); }
        state.observed_reports.insert(instance.instance_id.clone(), ReportObserved {
            execution_ref: execution_ref.to_owned(), report_ref: report_ref.to_owned(), origin: origin.clone(),
        });
        Ok(())
    }

    pub(crate) fn require_ack(&self, storage: &ComponentInstanceMetadataStore, instance: &ComponentInstanceRecord,
        report_ref: &str, caller_key: &str, disposition: &str, reason: Option<&str>, origin: &CurrentTaskOrigin,
    ) -> Result<(), &'static str> {
        let _guard = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        let document = read_document(storage, instance)?;
        let ack = document.last_ack.as_ref().filter(|ack| ack.report_ref == report_ref && ack.caller_key == caller_key
            && ack.disposition.as_str() == disposition && ack.reason.as_deref() == reason)
            .ok_or("inspiration.report_commit_required")?;
        origin.require_bound(ack.origin.as_ref())
    }

    pub(crate) fn confirm_ack<G>(&self, storage: &ComponentInstanceMetadataStore, instance: &ComponentInstanceRecord,
        report_ref: &str, origin: &CurrentTaskOrigin, enter_commit: impl FnOnce() -> Result<G, &'static str>,
    ) -> Result<(), &'static str> {
        let mut state = self.inner.lock().map_err(|_| UNAVAILABLE)?;
        let mut document = read_document(storage, instance)?;
        let ack = document.last_ack.as_mut().filter(|ack| ack.report_ref == report_ref).ok_or(DENIED)?;
        origin.require_bound(ack.origin.as_ref())?;
        if ack.confirmed { return Ok(()); }
        ack.confirmed = true;
        document.revision = increment(document.revision)?;
        write_document(storage, instance, &document, || { origin.session.require_current()?; enter_commit() })?;
        state.observed_reports.remove(&instance.instance_id);
        Ok(())
    }
}

impl InspirationSessionDocument {
    pub(crate) fn require_execution(&self, execution_ref: &str, origin: &CurrentTaskOrigin) -> Result<(), &'static str> {
        let pending = self.pending.as_ref().filter(|pending| !pending.rejected && pending.execution_ref.as_deref() == Some(execution_ref))
            .ok_or(DENIED)?;
        origin.require_bound(pending.origin.as_ref())
    }

    pub(crate) fn renderer_view(&self) -> Value {
        serde_json::json!({"revision": self.revision, "draft_revision": self.draft_revision,
            "result_revision": self.result_revision, "draft": self.draft, "result": self.result,
            "pending": self.pending.as_ref().map(|attempt| serde_json::json!({
                "caller_key": attempt.caller_key, "execution_ref": attempt.execution_ref,
                "started": attempt.started, "rejected": attempt.rejected,
            })), "last_ack": self.last_ack.as_ref().map(|ack| serde_json::json!({
                "report_ref": ack.report_ref, "caller_key": ack.caller_key, "disposition": ack.disposition,
                "reason": ack.reason, "confirmed": ack.confirmed,
            })), "last_unconfirmed": self.last_unconfirmed.as_ref().map(|history| serde_json::json!({
                "caller_key": history.caller_key, "execution_ref": history.execution_ref,
                "report_ref": history.report_ref, "reason": history.reason,
            }))})
    }

    fn empty(instance: &ComponentInstanceRecord) -> Self {
        Self {
            schema_version: SESSION_SCHEMA_VERSION, person_id: instance.person_id.clone(), workspace_id: instance.workspace_id.clone(),
            instance_id: instance.instance_id.clone(), component_id: instance.component_id.clone(), component_version: instance.component_version.clone(),
            revision: 0, draft_revision: 0, result_revision: 0, draft: None, result: None, pending: None, last_ack: None,
            last_unconfirmed: None,
        }
    }

    fn validate(&self, instance: &ComponentInstanceRecord) -> Result<(), &'static str> {
        if self.schema_version != SESSION_SCHEMA_VERSION || self.person_id != instance.person_id || self.workspace_id != instance.workspace_id
            || self.instance_id != instance.instance_id || self.component_id != COMPONENT_ID || self.component_id != instance.component_id
            || self.component_version.is_empty() || self.component_version.len() > 64 || !self.component_version.is_ascii()
            || self.revision == 0 || self.revision > MAX_REVISION
            || self.draft_revision > self.revision || self.draft.is_some() != (self.draft_revision > 0)
            || self.result_revision > self.revision || self.result.is_some() != (self.result_revision > 0)
            || (self.pending.is_some() || self.last_ack.is_some() || self.last_unconfirmed.is_some()) && self.result.is_none()
        { return Err(INVALID); }
        if let Some(draft) = &self.draft { validate_draft(draft)?; }
        if let Some(result) = &self.result { validate_result(result)?; }
        if let Some(attempt) = &self.pending {
            if !valid_key(&attempt.caller_key) || attempt.activation_generation > MAX_REVISION
                || attempt.projection_mapping.as_ref().is_some_and(|mapping| mapping.validate_stored().is_err())
                || attempt.rejected && (!attempt.started || attempt.execution_ref.is_some())
                || attempt.origin.as_ref().is_some_and(|origin| !attempt.started || !origin.valid())
                || attempt.execution_ref.as_deref().is_some_and(|id| !attempt.started || !valid_execution_ref(id)) {
                return Err(INVALID);
            }
        }
        if let Some(ack) = &self.last_ack {
            if !valid_key(&ack.report_ref) || !valid_execution_ref(&ack.execution_ref) || !valid_key(&ack.caller_key)
                || ack.origin.as_ref().is_some_and(|origin| !origin.valid())
                || !valid_ack_reason(ack.disposition, ack.reason.as_deref()) || self.pending.is_some() && !ack.confirmed
            { return Err(INVALID); }
        }
        if let Some(history) = &self.last_unconfirmed {
            if !valid_key(&history.caller_key) || history.execution_ref.as_deref().is_some_and(|value| !valid_execution_ref(value))
                || history.report_ref.as_deref().is_some_and(|value| !valid_key(value) || history.execution_ref.is_none())
            { return Err(INVALID); }
        }
        Ok(())
    }
}

impl Attempt {
    pub(crate) fn require_origin(&self, origin: &CurrentTaskOrigin) -> Result<(), &'static str> {
        origin.require_bound(self.origin.as_ref())
    }
}

fn require_claim(state: &OwnerState, instance: &ComponentInstanceRecord, claim: &str) -> Result<(), &'static str> {
    state.claims.get(&instance.instance_id).is_some_and(|found| found == claim)
        .then_some(()).ok_or(DENIED)
}

fn require_idle(document: &InspirationSessionDocument) -> Result<(), &'static str> {
    (document.pending.is_none() && document.last_ack.as_ref().is_none_or(|ack| ack.confirmed))
        .then_some(()).ok_or("inspiration.previous_attempt_unsettled")
}

fn expect_revision(actual: u64, expected: u64) -> Result<(), &'static str> {
    (actual == expected).then_some(()).ok_or(CONFLICT)
}

fn increment(revision: u64) -> Result<u64, &'static str> {
    revision.checked_add(1).filter(|value| *value <= MAX_REVISION).ok_or(INVALID)
}

fn valid_key(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
}

fn plain_id(value: &str) -> bool {
    value.strip_prefix("instance-").is_some_and(|tail| tail.len() == 32 && lowercase_hex(tail))
}

fn valid_execution_ref(value: &str) -> bool {
    value.strip_prefix("task:").is_some_and(|tail| tail.len() == 64 && lowercase_hex(tail))
}

fn lowercase_hex(value: &str) -> bool {
    value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_ack_reason(disposition: ReportDisposition, reason: Option<&str>) -> bool {
    match disposition {
        ReportDisposition::Accepted => reason.is_none(),
        ReportDisposition::Dropped => reason.is_some_and(|text| !text.is_empty() && text.len() <= 2048 && !text.chars().any(char::is_control)),
    }
}

fn validate_draft(value: &Value) -> Result<(), &'static str> {
    let fields = value.as_object().ok_or(INVALID)?;
    if fields.len() != 5 || !valid_template(&value["draft"]) || !valid_rich_document(&value["extra_prompt"])
        || value["rounds_input"].as_u64().is_none_or(|rounds| rounds > MAX_REVISION)
        || value["template_library"].as_array().is_none_or(|items| !items.iter().all(valid_template))
        || !value["selected_template_id"].is_string()
        || serde_json::to_vec(value).map_err(|_| INVALID)?.len() > MAX_DRAFT_BYTES
    { return Err(INVALID); }
    Ok(())
}

fn validate_result(value: &Value) -> Result<(), &'static str> {
    let fields = value.as_object().ok_or(INVALID)?;
    let session = &value["session"];
    if fields.len() != 7 || !valid_template(&value["template"]) || !valid_rich_document(&value["extra_prompt"])
        || value["rounds_input"].as_u64().is_none_or(|rounds| rounds > MAX_REVISION)
        || !(session.is_null() || valid_generation_session(session))
        || !(value["active_execution_ref"].is_null() || value["active_execution_ref"].as_str().is_some_and(valid_execution_ref))
        || !(value["delivery_timing"].is_null() || value["delivery_timing"].is_object())
        || value["reattach_required_asset_ids"].as_array().is_none_or(|items| !items.iter().all(Value::is_string))
        || !["session", "active_execution_ref", "delivery_timing"].iter().all(|key| fields.contains_key(*key))
    { return Err(INVALID); }
    let session_bytes = serde_json::to_vec(session).map_err(|_| INVALID)?.len();
    let snapshot_bytes = serde_json::to_vec(value).map_err(|_| INVALID)?.len();
    if session_bytes > MAX_RESULT_BYTES || snapshot_bytes.saturating_sub(session_bytes) > MAX_SNAPSHOT_METADATA_BYTES {
        return Err(INVALID);
    }
    Ok(())
}

fn valid_rich_document(value: &Value) -> bool {
    value["parts"].as_array().is_some_and(|parts| parts.iter().all(|part|
        match part["kind"].as_str() {
            Some("text") => part["text"].is_string(),
            Some("image") => part["alt"].is_string() && (part["binding"]["handle"].is_object()
                && part["asset_ref"].is_string() || part["dataUrl"].is_string() && part["legacy_inline"] == true),
            _ => false,
        }))
}

fn valid_template(value: &Value) -> bool {
    value["schema_version"] == "1"
        && ["template_id", "name", "task_instruction", "combination_pattern"].iter().all(|key| value[*key].is_string())
        && value["template_revision"].is_u64()
        && value["row_axis"]["entries"].as_array().is_some_and(|items| items.iter().all(Value::is_object))
        && value["fields"].as_array().is_some_and(|items| items.iter().all(|field| valid_rich_document(&field["explanation"])))
}

fn valid_generation_session(value: &Value) -> bool {
    value["schema_version"] == "1" && valid_template(&value["template"]) && valid_rich_document(&value["extra_prompt"])
        && value["rounds"].as_array().is_some_and(|rounds| rounds.iter().all(|round| {
            ["rows", "rejected_rows"].iter().all(|key| round[*key].as_array().is_some_and(|rows|
                rows.iter().all(|row| row["values"].is_object()
                    && (row["rejected_history"].is_null() || row["rejected_history"].is_array()))))
                && round["candidate_revisions"].is_object() && round["attempts"].is_array()
                && round["attempt_history"].as_array().is_some_and(|items| items.iter().all(Value::is_array))
        }))
}

fn read_document(storage: &ComponentInstanceMetadataStore, instance: &ComponentInstanceRecord)
    -> Result<InspirationSessionDocument, &'static str> {
    if instance.component_id != COMPONENT_ID || !plain_id(&instance.instance_id) { return Err(DENIED); }
    let Some(directory) = storage.inspiration_session_directory(&instance.person_id, false)? else {
        return Ok(InspirationSessionDocument::empty(instance));
    };
    let path = directory.join(format!("{}.json", instance.instance_id));
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(InspirationSessionDocument::empty(instance)),
        Err(_) => return Err(UNAVAILABLE),
    };
    if !metadata.is_file() || activation_unsafe_entry(&metadata) || metadata.len() > MAX_FILE_BYTES as u64 { return Err(INVALID); }
    let mut bytes = Vec::new();
    fs::File::open(path).map_err(|_| UNAVAILABLE)?.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut bytes).map_err(|_| UNAVAILABLE)?;
    if bytes.len() > MAX_FILE_BYTES { return Err(INVALID); }
    let document: InspirationSessionDocument = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    document.validate(instance)?;
    Ok(document)
}

fn write_document<G>(storage: &ComponentInstanceMetadataStore, instance: &ComponentInstanceRecord, document: &InspirationSessionDocument,
    enter_commit: impl FnOnce() -> Result<G, &'static str>) -> Result<(), &'static str> {
    document.validate(instance)?;
    let bytes = serde_json::to_vec(document).map_err(|_| INVALID)?;
    if bytes.len() > MAX_FILE_BYTES { return Err(INVALID); }
    let directory = storage.inspiration_session_directory(&instance.person_id, true)?.ok_or(UNAVAILABLE)?;
    let target = directory.join(format!("{}.json", instance.instance_id));
    let temporary = directory.join(format!(".{}.{}.tmp", instance.instance_id, random_hex(16)?));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&temporary).map_err(|_| UNAVAILABLE)?;
    let written = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    let finish = (|| {
        written.map_err(|_| UNAVAILABLE)?;
        let _commit = enter_commit()?;
        #[cfg(windows)]
        let result = yichen_webview_native::durable_move(&temporary, &target, true);
        #[cfg(not(windows))]
        let result = fs::rename(&temporary, &target);
        result.map_err(|_| "inspiration.write_outcome_unknown")
    })();
    if finish.is_err() { let _ = fs::remove_file(&temporary); }
    finish
}

#[cfg(test)]
#[path = "inspiration_owner_tests.rs"]
mod tests;
