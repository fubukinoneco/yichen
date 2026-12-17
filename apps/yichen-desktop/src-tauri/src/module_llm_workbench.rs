use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, Weak};

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, WebviewWindow};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, LlmToolboxAssetBinding, TraceContext,
};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::llm_workbench::{DesktopLlmWorkbenchState, NativeWorkbenchSession};
use crate::private_tool_host::PrivateToolBinding;
use crate::private_tool_runtime::readonly_input::{
    CapturedReadonlyInput, NativeReadonlyInputGrant,
};
use crate::private_tool_runtime::task_draft::{NATIVE_TASK_DRAFT_OPERATION, NativeTaskDraftGrant};
use crate::private_tool_runtime::{
    AuthorizedPrivateToolCaller, DesktopPrivateToolState, PrivateToolLoanRegistration,
    RuntimeResourceHoldings,
};
use crate::private_tool_worker_assets::DesktopPrivateToolWorkerAssets;

pub(crate) const MODULE_TASK_PORT_REF: &str = "port:llm-workbench-module-v2";
const INVALID: &str = "llm.workbench.module_request_invalid";
const SCOPE_UNAVAILABLE: &str = "llm.workbench.module_scope_unavailable";
const SCOPE_DENIED: &str = "llm.workbench.module_scope_denied";
const WORKER_UNAVAILABLE: &str = "llm.workbench.module_worker_unavailable";
const REGISTRATION_UNKNOWN: &str = "llm.workbench.module_grant_registration_unknown";

#[derive(Default)]
enum ModuleSessionGrantCache {
    #[default]
    NeverAttempted,
    RegistrationUnknown,
    Bound(String),
}

impl ModuleSessionGrantCache {
    fn credential(
        &mut self,
        register: impl FnOnce() -> Result<String, &'static str>,
    ) -> Result<String, &'static str> {
        match self {
            Self::Bound(secret) => return Ok(secret.clone()),
            Self::RegistrationUnknown => return Err(REGISTRATION_UNKNOWN),
            Self::NeverAttempted => {}
        }
        // The original closure may send before its reply is lost or rejected.
        // Its original error is not proof that registration had no effect.
        *self = Self::RegistrationUnknown;
        let secret = register()?;
        *self = Self::Bound(secret.clone());
        Ok(secret)
    }

    fn cleanup_scope(&self, scope_ref: &str) -> Result<Option<Value>, &'static str> {
        match self {
            Self::NeverAttempted => Ok(None),
            Self::RegistrationUnknown => Err(REGISTRATION_UNKNOWN),
            Self::Bound(secret) => Ok(Some(json!({"scope_ref": scope_ref, "grant_ref": secret}))),
        }
    }

    fn finish_release(
        &mut self,
        revoked: &AtomicBool,
        prepared_loans: &Mutex<BTreeSet<String>>,
    ) -> Result<(), &'static str> {
        if matches!(self, Self::RegistrationUnknown) {
            return Err(REGISTRATION_UNKNOWN);
        }
        let mut references = prepared_loans.lock().map_err(|_| SCOPE_UNAVAILABLE)?;
        *self = Self::NeverAttempted;
        references.clear();
        revoked.store(true, Ordering::Release);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModuleWorkbenchTaskOperation {
    Submit,
    Get,
    List,
    Cancel,
    TerminalReportPull,
    TerminalReportAck,
}

impl ModuleWorkbenchTaskOperation {
    pub(crate) fn feature_slice(self) -> &'static str {
        match self {
            Self::Submit => "llm.task.submit",
            Self::Get => "llm.task.get",
            Self::List => "llm.task.list",
            Self::Cancel => "llm.task.cancel",
            Self::TerminalReportPull => "llm.task.terminal_report.pull",
            Self::TerminalReportAck => "llm.task.terminal_report.ack",
        }
    }

    pub(crate) fn sidecar_operation(self) -> &'static str {
        match self {
            Self::Submit => "module.llm_workbench.task.submit",
            Self::Get => "module.llm_workbench.task.get",
            Self::List => "module.llm_workbench.task.list",
            Self::Cancel => "module.llm_workbench.task.cancel",
            Self::TerminalReportPull => "module.llm_workbench.task.terminal-report.pull",
            Self::TerminalReportAck => "module.llm_workbench.task.terminal-report.ack",
        }
    }

    fn command(self) -> &'static str {
        match self {
            Self::TerminalReportPull => "module.llm_workbench.task.terminal_report.pull",
            Self::TerminalReportAck => "module.llm_workbench.task.terminal_report.ack",
            _ => self.sidecar_operation(),
        }
    }

    pub(crate) fn standard_operation(self) -> &'static str {
        match self {
            Self::TerminalReportPull => "llm.task.terminal-report.pull",
            Self::TerminalReportAck => "llm.task.terminal-report.ack",
            _ => self.feature_slice(),
        }
    }
}

/// Reviewed native-owner metadata, not a browser manifest or a Task producer
/// binding. The original module owner must authorize this exact declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModuleWorkbenchDeclaration {
    module_id: String,
    module_version: String,
    declaration_ref: String,
    feature_slices: BTreeSet<String>,
    task_type_ids: BTreeSet<String>,
    private_tools: Option<Value>,
    readonly_worker_module_ref: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SequenceMcpTaskSelector {
    pub(crate) package_id: String,
    pub(crate) resource_sha256: String,
}

impl SequenceMcpTaskSelector {
    fn validate(&self) -> Result<(), &'static str> {
        if self.package_id.len() > 128 || !self.package_id.strip_prefix("user.tools.").is_some_and(|suffix| {
            suffix.split('.').all(|segment| segment.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && segment.bytes().all(|digit| digit.is_ascii_lowercase() || digit.is_ascii_digit() || digit == b'_'))
        }) || self.resource_sha256.len() != 64 || !self.resource_sha256.bytes().all(|digit|
            digit.is_ascii_digit() || (b'a'..=b'f').contains(&digit))
        {
            return Err(INVALID);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SequenceSkillTaskSelector {
    package_id: String,
    version: String,
    content_pin: String,
}

impl SequenceSkillTaskSelector {
    fn validate(&self) -> Result<(), &'static str> {
        fn hash(value: &str) -> bool {
            value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }
        if self.package_id.len() > 128
            || !self.package_id.strip_prefix("user.tools.imported_agent_skill.s_").is_some_and(|name| {
                !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            })
            || !hash(&self.version) || !hash(&self.content_pin) {
            return Err(INVALID);
        }
        Ok(())
    }
}

impl ModuleWorkbenchDeclaration {
    pub(crate) fn new(
        module_id: &str,
        module_version: &str,
        declaration_ref: &str,
        feature_slices: &[&str],
        task_type_ids: &[&str],
        private_tools: Option<Value>,
    ) -> Result<Self, &'static str> {
        if !valid_ref(module_id, 128)
            || !valid_value(module_version, 128)
            || !valid_ref(declaration_ref, 192)
            || feature_slices.is_empty()
            || feature_slices.len() > 6
            || task_type_ids.len() > 128
            || task_type_ids.iter().any(|value| !valid_ref(value, 192))
            || private_tools
                .as_ref()
                .is_some_and(|value| !value.is_object())
        {
            return Err(INVALID);
        }
        let allowed = [
            "llm.task.submit",
            "llm.task.get",
            "llm.task.list",
            "llm.task.cancel",
            "llm.task.terminal_report.pull",
            "llm.task.terminal_report.ack",
        ];
        let features: BTreeSet<_> = feature_slices
            .iter()
            .map(|value| (*value).to_owned())
            .collect();
        let types: BTreeSet<_> = task_type_ids
            .iter()
            .map(|value| (*value).to_owned())
            .collect();
        if features.len() != feature_slices.len()
            || types.len() != task_type_ids.len()
            || features
                .iter()
                .any(|value| !allowed.contains(&value.as_str()))
            || (private_tools.is_some() && !features.contains("llm.task.submit"))
        {
            return Err(INVALID);
        }
        if let Some(value) = private_tools.as_ref().and_then(|value| value.get("sequence_mcp")) {
            let selector: SequenceMcpTaskSelector = serde_json::from_value(value.clone()).map_err(|_| INVALID)?;
            selector.validate()?;
            if types.is_empty() {
                return Err(INVALID);
            }
        }
        if let Some(value) = private_tools.as_ref().and_then(|value| value.get("sequence_skill")) {
            let selector: SequenceSkillTaskSelector = serde_json::from_value(value.clone()).map_err(|_| INVALID)?;
            selector.validate()?;
            if types.is_empty() {
                return Err(INVALID);
            }
        }
        Ok(Self {
            module_id: module_id.to_owned(),
            module_version: module_version.to_owned(),
            declaration_ref: declaration_ref.to_owned(),
            feature_slices: features,
            task_type_ids: types,
            private_tools,
            readonly_worker_module_ref: None,
        })
    }

    pub(crate) fn with_readonly_input_worker(
        mut self,
        module_ref: &str,
    ) -> Result<Self, &'static str> {
        if self.private_tools.is_none()
            || !valid_ref(module_ref, 192)
            || !module_ref.starts_with(&format!("{}.", self.module_id))
        {
            return Err(INVALID);
        }
        self.readonly_worker_module_ref = Some(module_ref.to_owned());
        Ok(self)
    }

    pub(crate) fn module_id(&self) -> &str {
        &self.module_id
    }
    pub(crate) fn declaration_ref(&self) -> &str {
        &self.declaration_ref
    }
    pub(crate) fn module_version(&self) -> &str {
        &self.module_version
    }
    pub(crate) fn feature_slices(&self) -> &BTreeSet<String> {
        &self.feature_slices
    }
    pub(crate) fn task_type_ids(&self) -> &BTreeSet<String> {
        &self.task_type_ids
    }
    pub(crate) fn private_tools(&self) -> Option<&Value> {
        self.private_tools.as_ref()
    }
}

/// Implemented by the existing native business owner. `feature_slice == None`
/// authorizes initial capture; subsequent calls recheck the same owner and
/// declaration, including any pending-object or lifecycle authorization.
pub(crate) trait ModuleWorkbenchOwnerPort: Send + Sync {
    fn authorize(
        &self,
        scope: &AuthenticatedInterconnectScope,
        declaration: &ModuleWorkbenchDeclaration,
        owner_instance_ref: &str,
        feature_slice: Option<&str>,
        task_type_id: Option<&str>,
    ) -> Result<(), &'static str>;

    fn capture_private_resources(
        &self,
        scope: &AuthenticatedInterconnectScope,
        loan_id: &str,
    ) -> Result<RuntimeResourceHoldings, &'static str>;

    fn capture_private_readonly_inputs(
        &self,
        _scope: &AuthenticatedInterconnectScope,
        _loan_id: &str,
        _prepared_bindings: &[PrivateToolBinding],
    ) -> Result<Vec<NativeReadonlyInputGrant>, &'static str> {
        Ok(Vec::new())
    }

    fn capture_private_task_draft(
        &self,
        _scope: &AuthenticatedInterconnectScope,
        _loan_id: &str,
        _prepared_bindings: &[PrivateToolBinding],
    ) -> Result<Option<NativeTaskDraftGrant>, &'static str> {
        Ok(None)
    }
}

/// Exact input to the original dispatcher and its unmodified result. This is
/// attempt material, not proof of sending: Err may precede dispatch or mean an
/// unknown outcome. Only validated original Ok responses can become evidence.
pub(crate) struct ModuleTaskDispatchAttempt {
    pub(crate) canonical_request: Value,
    pub(crate) result: Result<Value, &'static str>,
}

impl ModuleTaskDispatchAttempt {
    fn dispatch(
        canonical_request: Value,
        dispatch: impl FnOnce(Value) -> Result<Value, &'static str>,
    ) -> Self {
        let result = dispatch(canonical_request.clone());
        Self {
            canonical_request,
            result,
        }
    }
}

struct CapturedModuleScope {
    scope_ref: String,
    identity: AuthenticatedInterconnectScope,
    owner_instance_ref: String,
    declaration: ModuleWorkbenchDeclaration,
    owner: Arc<dyn ModuleWorkbenchOwnerPort>,
    revoked: AtomicBool,
    native_session: NativeWorkbenchSession,
    session_grant: Mutex<ModuleSessionGrantCache>,
    preparation: Mutex<()>,
    prepared_loans: Mutex<BTreeSet<String>>,
}

/// No Deserialize implementation: only capture by an authenticated native
/// module owner can create this capability. Closing a view does not revoke it.
#[derive(Clone)]
pub(crate) struct AuthorizedModuleWorkbenchScope(Arc<CapturedModuleScope>);

impl AuthorizedModuleWorkbenchScope {
    #[cfg(test)]
    pub(crate) fn capture_readonly_input_test_scope(
        identity: &DesktopIdentityState,
        session: NativeWorkbenchSession,
        module_id: &str,
        scope_ref: &str,
        owner: Arc<dyn ModuleWorkbenchOwnerPort>,
    ) -> Self {
        let scope = identity
            .authenticated_interconnect_scope()
            .unwrap()
            .unwrap();
        let declaration = ModuleWorkbenchDeclaration::new(
            module_id,
            "1.0",
            "declaration:readonly-test",
            &["llm.task.submit"],
            &[],
            Some(json!({})),
        )
        .unwrap();
        owner
            .authorize(&scope, &declaration, "original-owner", None, None)
            .unwrap();
        assert!(session.matches_owner(&scope));
        session.require_current().unwrap();
        Self(Arc::new(CapturedModuleScope {
            scope_ref: scope_ref.to_owned(),
            identity: scope,
            owner_instance_ref: "original-owner".to_owned(),
            declaration,
            owner,
            revoked: AtomicBool::new(false),
            native_session: session,
            session_grant: Mutex::new(ModuleSessionGrantCache::default()),
            preparation: Mutex::new(()),
            prepared_loans: Mutex::new(BTreeSet::new()),
        }))
    }

    pub(crate) fn authorize_cleanup(
        &self,
        identity: &DesktopIdentityState,
    ) -> Result<(), &'static str> {
        identity.with_current_interconnect_scope(&self.0.identity, |_| Ok(()))?;
        self.0.native_session.require_current()?;
        Ok(())
    }

    pub(crate) fn try_release_window(&self) -> Result<Option<MutexGuard<'_, ()>>, &'static str> {
        match self.0.preparation.try_lock() {
            Ok(guard) => Ok(Some(guard)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Poisoned(_)) => Err(SCOPE_UNAVAILABLE),
        }
    }

    pub(crate) fn prepared_loan_refs(&self) -> Result<Vec<String>, &'static str> {
        Ok(self
            .0
            .prepared_loans
            .lock()
            .map_err(|_| SCOPE_UNAVAILABLE)?
            .iter()
            .cloned()
            .collect())
    }

    pub(crate) fn observe_original_loan(
        &self,
        identity: &DesktopIdentityState,
        tools: &DesktopPrivateToolState,
        registration: &PrivateToolLoanRegistration,
        execution_ref: &str,
        external_task_ref: &str,
    ) -> Result<crate::private_tool_runtime::ModuleLoanObservation, &'static str> {
        self.authorize(identity, ModuleWorkbenchTaskOperation::Get, None)?;
        if !self.prepared_loan_refs()?.contains(&registration.loan_id) {
            return Err(SCOPE_DENIED);
        }
        let observation = tools.observe_original_module_loan(
            &self.original_private_caller()?, registration, execution_ref, external_task_ref,
        )?;
        self.ensure_current(identity, ModuleWorkbenchTaskOperation::Get, None)?;
        Ok(observation)
    }

    pub(crate) fn cleanup_scope(&self) -> Result<Option<Value>, &'static str> {
        self.0
            .session_grant
            .lock()
            .map_err(|_| SCOPE_UNAVAILABLE)?
            .cleanup_scope(self.scope_ref())
    }

    pub(crate) fn finish_release(&self) -> Result<(), &'static str> {
        self.0
            .session_grant
            .lock()
            .map_err(|_| SCOPE_UNAVAILABLE)?
            .finish_release(&self.0.revoked, &self.0.prepared_loans)
    }

    pub(crate) fn release(
        &self,
        identity: &DesktopIdentityState,
        workbench: &DesktopLlmWorkbenchState,
    ) -> Result<bool, &'static str> {
        if self.0.revoked.load(Ordering::Acquire) {
            return Ok(true);
        }
        workbench.release_module_grant(identity, self)
    }

    pub(crate) fn release_unsubmitted_tools(
        &self,
        identity: &DesktopIdentityState,
        tools: &DesktopPrivateToolState,
        loan_id: &str,
    ) -> Result<(), &'static str> {
        let _preparation = self.0.preparation.lock().map_err(|_| SCOPE_UNAVAILABLE)?;
        self.authorize_cleanup(identity)?;
        if !self
            .0
            .prepared_loans
            .lock()
            .map_err(|_| SCOPE_UNAVAILABLE)?
            .contains(loan_id)
        {
            return Err(SCOPE_DENIED);
        }
        tools.release_unsubmitted(&self.original_private_caller()?, loan_id)?;
        self.0
            .prepared_loans
            .lock()
            .map_err(|_| SCOPE_UNAVAILABLE)?
            .remove(loan_id);
        Ok(())
    }
    pub(crate) fn scope_ref(&self) -> &str {
        &self.0.scope_ref
    }
    pub(crate) fn person_id(&self) -> &str {
        &self.0.identity.native.owner_person_id
    }
    pub(crate) fn module_id(&self) -> &str {
        &self.0.declaration.module_id
    }
    pub(crate) fn owner_instance_ref(&self) -> &str {
        &self.0.owner_instance_ref
    }
    pub(crate) fn runtime_instance_ref(&self) -> &str {
        self.0.native_session.runtime_instance_ref()
    }

    pub(crate) fn native_session(&self) -> &NativeWorkbenchSession {
        &self.0.native_session
    }

    pub(crate) fn sequence_mcp_selector(&self, task_type_id: Option<&str>) -> Result<Option<SequenceMcpTaskSelector>, &'static str> {
        let Some(value) = self.0.declaration.private_tools.as_ref().and_then(|value| value.get("sequence_mcp")) else {
            return Ok(None);
        };
        if !task_type_id.is_some_and(|kind| self.0.declaration.task_type_ids.contains(kind)) {
            return Err(SCOPE_DENIED);
        }
        let selector: SequenceMcpTaskSelector = serde_json::from_value(value.clone()).map_err(|_| INVALID)?;
        selector.validate()?;
        Ok(Some(selector))
    }

    pub(crate) fn sequence_mcp_task_scope(&self) -> Value {
        let scope = &self.0.identity;
        json!({"owner_person_id": scope.native.owner_person_id,
               "subject_id": scope.native.native_principal_id, "identity_epoch": scope.epoch,
               "workspace_id": scope.native.personal_workspace_id, "workbench_worker": self.runtime_instance_ref(),
               "module_id": self.module_id(), "module_scope_ref": self.scope_ref()})
    }

    pub(crate) fn sequence_skill_selector(&self, task_type_id: Option<&str>) -> Result<Option<SequenceSkillTaskSelector>, &'static str> {
        let Some(value) = self.0.declaration.private_tools.as_ref().and_then(|value| value.get("sequence_skill")) else {
            return Ok(None);
        };
        if !task_type_id.is_some_and(|kind| self.0.declaration.task_type_ids.contains(kind)) {
            return Err(SCOPE_DENIED);
        }
        let selector: SequenceSkillTaskSelector = serde_json::from_value(value.clone()).map_err(|_| INVALID)?;
        selector.validate()?;
        Ok(Some(selector))
    }

    pub(crate) fn with_native_session_grant(
        &self,
        runtime_instance_ref: &str,
        register: impl FnOnce() -> Result<String, &'static str>,
    ) -> Result<String, &'static str> {
        self.0.native_session.require_current()?;
        if runtime_instance_ref != self.runtime_instance_ref() {
            return Err("llm.workbench.module_session_changed");
        }
        // Registration never holds an identity guard. A new worker needs a
        // new owner scope, not a rebind or a replay of this scope's old task.
        self.0
            .session_grant
            .lock()
            .map_err(|_| SCOPE_UNAVAILABLE)?
            .credential(register)
    }

    pub(crate) fn authorize(
        &self,
        identity: &DesktopIdentityState,
        operation: ModuleWorkbenchTaskOperation,
        task_type_id: Option<&str>,
    ) -> Result<(), &'static str> {
        self.ensure_current(identity, operation, task_type_id)?;
        self.0.owner.authorize(
            &self.0.identity,
            &self.0.declaration,
            &self.0.owner_instance_ref,
            Some(operation.feature_slice()),
            task_type_id,
        )
    }

    /// Bounded identity/permission check while the existing manager lock is
    /// held. Original business-owner authorization happens before that lock.
    pub(crate) fn ensure_current(
        &self,
        identity: &DesktopIdentityState,
        operation: ModuleWorkbenchTaskOperation,
        task_type_id: Option<&str>,
    ) -> Result<(), &'static str> {
        if self.0.revoked.load(Ordering::Acquire)
            || !self
                .0
                .declaration
                .feature_slices
                .contains(operation.feature_slice())
            || (operation == ModuleWorkbenchTaskOperation::Submit
                && match task_type_id {
                    Some(value) => !self.0.declaration.task_type_ids.contains(value),
                    None => !self.0.declaration.task_type_ids.is_empty(),
                })
        {
            return Err(SCOPE_DENIED);
        }
        identity.with_current_interconnect_scope(&self.0.identity, |_| Ok(()))?;
        if !self.0.native_session.matches_owner(&self.0.identity) {
            return Err(SCOPE_DENIED);
        }
        self.0.native_session.require_current()?;
        Ok(())
    }

    pub(crate) fn native_private_caller(
        &self,
        identity: &DesktopIdentityState,
        task_type_id: Option<&str>,
    ) -> Result<AuthorizedPrivateToolCaller, &'static str> {
        self.authorize(identity, ModuleWorkbenchTaskOperation::Submit, task_type_id)?;
        // Loan identity follows this native grant, not another grant issued
        // to the same persistent module owner or a browser view instance.
        self.original_private_caller()
    }

    fn original_private_caller(&self) -> Result<AuthorizedPrivateToolCaller, &'static str> {
        AuthorizedPrivateToolCaller::module(&self.0.identity, self.module_id(), self.scope_ref())?
            .with_workbench_session(&self.0.identity, self.0.native_session.clone())
    }

    pub(crate) fn registration_payload(&self) -> Value {
        json!({
            "scope_ref": self.scope_ref(),
            "auth_epoch": self.0.identity.epoch,
            "person_id": self.person_id(),
            "native_principal_id": self.0.identity.native.native_principal_id,
            "workspace_id": self.0.identity.native.personal_workspace_id,
            "module_id": self.module_id(),
            "module_version": self.0.declaration.module_version,
            "declaration_ref": self.0.declaration.declaration_ref,
            "owner_instance_ref": self.owner_instance_ref(),
            "feature_slices": self.0.declaration.feature_slices,
            "task_type_ids": self.0.declaration.task_type_ids,
            "private_tools": self.0.declaration.private_tools,
            "native_runtime_instance_ref": self.runtime_instance_ref(),
        })
    }

    pub(crate) fn task_request(
        &self,
        identity: &DesktopIdentityState,
        workbench: &DesktopLlmWorkbenchState,
        operation: ModuleWorkbenchTaskOperation,
        trace: TraceContext,
        request: Value,
    ) -> Result<Value, &'static str> {
        self.task_request_attempt(identity, workbench, operation, trace, request)?
            .result
    }

    pub(crate) fn task_request_attempt(
        &self,
        identity: &DesktopIdentityState,
        workbench: &DesktopLlmWorkbenchState,
        operation: ModuleWorkbenchTaskOperation,
        trace: TraceContext,
        request: Value,
    ) -> Result<ModuleTaskDispatchAttempt, &'static str> {
        let (task, task_type) = module_task_payload(operation, request)?;
        self.authorize(identity, operation, task_type.as_deref())?;
        Ok(ModuleTaskDispatchAttempt::dispatch(task, |task| {
            let response = workbench.module_task_request(
                identity,
                self,
                operation,
                trace,
                task,
                task_type.as_deref(),
            )?;
            if let Err(error) = self.authorize(identity, operation, task_type.as_deref()) {
                return Err(if operation == ModuleWorkbenchTaskOperation::Submit {
                    "llm.workbench.private_tool.outcome_unknown"
                } else {
                    error
                });
            }
            if operation == ModuleWorkbenchTaskOperation::TerminalReportAck
                && response.get("schema_version").and_then(Value::as_str) == Some("2.0")
                && response.get("operation").and_then(Value::as_str)
                    == Some("llm.task.terminal-report.ack.result")
                && response.get("acknowledged").and_then(Value::as_bool) == Some(true)
            {
                // Cleanup cannot replace the already validated original ACK.
                let _ = self.release(identity, workbench);
            }
            Ok(response)
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_private_tools(
        &self,
        identity: &DesktopIdentityState,
        workbench: &DesktopLlmWorkbenchState,
        tools: &DesktopPrivateToolState,
        workers: &DesktopPrivateToolWorkerAssets,
        command_id: &str,
        caller_key: &str,
        trace: TraceContext,
        task_type_id: Option<&str>,
    ) -> Result<PrivateToolLoanRegistration, &'static str> {
        // Only the caller's native preparation/resource-capture window is
        // borrowed here. Task admission remains owned by the existing locks.
        let _preparation = self.0.preparation.lock().map_err(|_| SCOPE_UNAVAILABLE)?;
        self.authorize(identity, ModuleWorkbenchTaskOperation::Submit, task_type_id)?;
        let declaration = self
            .0
            .declaration
            .private_tools
            .clone()
            .ok_or(SCOPE_DENIED)?;
        let prepared =
            workbench.prepare_module_private_tools(identity, self, trace, task_type_id)?;
        let prepared_bindings = prepared.bindings().to_vec();
        let worker = self
            .0
            .declaration
            .readonly_worker_module_ref
            .as_deref()
            .map(|module_ref| {
                workers.module_readonly_profile(self.module_id(), module_ref, &prepared_bindings)
            })
            .transpose()?;
        let caller = self.native_private_caller(identity, task_type_id)?;
        let registration = tools.register_prepared_for_request_with_resources(
            caller,
            command_id,
            MODULE_TASK_PORT_REF,
            caller_key,
            json!({"declaration": declaration, "module_scope": self.registration_payload(),
                "task_type_id": task_type_id, "readonly_worker_module_ref": self.0.declaration.readonly_worker_module_ref}),
            prepared,
            |loan_id| {
                self.authorize(identity, ModuleWorkbenchTaskOperation::Submit, task_type_id)?;
                let mut holdings = self
                    .0
                    .owner
                    .capture_private_resources(&self.0.identity, loan_id)?;
                if holdings.execution.is_some()
                    || holdings.owner.is_some()
                    || !holdings.owner_task_scopes.is_empty()
                    || holdings.owner_handoff.is_some()
                    || holdings.worker_module.is_some()
                    || holdings.task_source.is_some()
                    || holdings.handoff_source.is_some()
                    || !holdings.readonly_inputs.is_empty()
                    || holdings.task_draft.is_some()
                {
                    return Err("llm.workbench.module_resource_adapter_unavailable");
                }
                let grants = self.0.owner.capture_private_readonly_inputs(
                    &self.0.identity,
                    loan_id,
                    &prepared_bindings,
                )?;
                holdings.readonly_inputs = CapturedReadonlyInput::capture_all(
                    self,
                    identity,
                    loan_id,
                    task_type_id,
                    &prepared_bindings,
                    grants,
                )?;
                if prepared_bindings.iter().any(|binding| binding.host_operation == NATIVE_TASK_DRAFT_OPERATION) {
                    holdings.task_draft = self.0.owner.capture_private_task_draft(
                        &self.0.identity, loan_id, &prepared_bindings,
                    )?;
                }
                self.authorize(identity, ModuleWorkbenchTaskOperation::Submit, task_type_id)?;
                if !holdings.readonly_inputs.is_empty() {
                    let worker = worker.as_ref().ok_or(WORKER_UNAVAILABLE)?;
                    worker.require_module_readonly_owner(self.module_id())?;
                    for binding in &prepared_bindings {
                        worker.boundary_for(binding)?;
                    }
                    holdings.worker_module = Some(worker.clone());
                } else if worker.is_some() {
                    return Err("llm.workbench.module_resource_adapter_unavailable");
                }
                Ok(holdings)
            },
        )?;
        self.0
            .prepared_loans
            .lock()
            .map_err(|_| SCOPE_UNAVAILABLE)?
            .insert(registration.loan_id.clone());
        Ok(registration)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn submit_with_private_tools(
        &self,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        workbench: &DesktopLlmWorkbenchState,
        tools: &DesktopPrivateToolState,
        loan_id: &str,
        trace: TraceContext,
        request: Value,
    ) -> Result<Value, &'static str> {
        self.submit_with_private_tools_attempt(
            app, identity, workbench, tools, loan_id, trace, request,
        )?
        .result
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn submit_with_private_tools_attempt(
        &self,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        workbench: &DesktopLlmWorkbenchState,
        tools: &DesktopPrivateToolState,
        loan_id: &str,
        trace: TraceContext,
        request: Value,
    ) -> Result<ModuleTaskDispatchAttempt, &'static str> {
        let (task, task_type) = module_task_payload(ModuleWorkbenchTaskOperation::Submit, request)?;
        self.authorize(
            identity,
            ModuleWorkbenchTaskOperation::Submit,
            task_type.as_deref(),
        )?;
        Ok(ModuleTaskDispatchAttempt::dispatch(task, |task| {
            workbench.module_task_request_with_private_tools(
                app,
                tools,
                self,
                loan_id,
                trace,
                task,
                task_type.as_deref(),
            )
        }))
    }
}

#[derive(Clone, Default)]
pub(crate) struct DesktopModuleLlmWorkbenchState {
    scopes: Arc<Mutex<HashMap<String, Weak<CapturedModuleScope>>>>,
}

impl DesktopModuleLlmWorkbenchState {
    pub(crate) fn capture_owner_scope(
        &self,
        identity: &DesktopIdentityState,
        workbench: &DesktopLlmWorkbenchState,
        owner_instance_ref: &str,
        declaration: ModuleWorkbenchDeclaration,
        owner: Arc<dyn ModuleWorkbenchOwnerPort>,
    ) -> Result<AuthorizedModuleWorkbenchScope, &'static str> {
        if !valid_ref(owner_instance_ref, 192) {
            return Err(INVALID);
        }
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        owner.authorize(&scope, &declaration, owner_instance_ref, None, None)?;
        let native_session = workbench
            .runtime_bridge()
            .capture_native_session(&scope, &crate::ipc::fresh_trace()?)
            .map_err(|_| "llm.workbench.runtime_unavailable")?;
        let captured = AuthorizedModuleWorkbenchScope(Arc::new(CapturedModuleScope {
            scope_ref: format!("module-scope:{}", crate::ipc::random_hex(32)?),
            identity: scope,
            owner_instance_ref: owner_instance_ref.to_owned(),
            declaration,
            owner,
            revoked: AtomicBool::new(false),
            native_session,
            session_grant: Mutex::new(ModuleSessionGrantCache::default()),
            preparation: Mutex::new(()),
            prepared_loans: Mutex::new(BTreeSet::new()),
        }));
        identity.with_current_interconnect_scope(&captured.0.identity, |_| {
            let mut scopes = self.scopes.lock().map_err(|_| SCOPE_UNAVAILABLE)?;
            scopes.retain(|_, weak| {
                weak.upgrade().is_some_and(|entry| {
                    !entry.revoked.load(Ordering::Acquire)
                        && entry.native_session.matches_owner(&captured.0.identity)
                        && entry.native_session.require_current().is_ok()
                })
            });
            if scopes.len() >= 512 {
                return Err(SCOPE_UNAVAILABLE);
            }
            scopes.insert(captured.scope_ref().to_owned(), Arc::downgrade(&captured.0));
            Ok(())
        })?;
        Ok(captured)
    }

    pub(crate) fn revoke(
        &self,
        identity: &DesktopIdentityState,
        workbench: &DesktopLlmWorkbenchState,
        scope: &AuthorizedModuleWorkbenchScope,
    ) -> Result<bool, &'static str> {
        if !scope.release(identity, workbench)? {
            return Ok(false);
        }
        self.scopes
            .lock()
            .map_err(|_| SCOPE_UNAVAILABLE)?
            .remove(scope.scope_ref());
        Ok(true)
    }

    fn resolve(&self, scope_ref: &str) -> Result<AuthorizedModuleWorkbenchScope, &'static str> {
        self.scopes
            .lock()
            .map_err(|_| SCOPE_UNAVAILABLE)?
            .get(scope_ref)
            .and_then(Weak::upgrade)
            .map(AuthorizedModuleWorkbenchScope)
            .ok_or(SCOPE_DENIED)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModuleTaskCommand {
    contract_version: u16,
    scope_ref: String,
    request: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModulePrivateToolsPrepareCommand {
    contract_version: u16,
    scope_ref: String,
    caller_idempotency_key: String,
    #[serde(default)]
    task_type_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModulePrivateTaskSubmitCommand {
    contract_version: u16,
    scope_ref: String,
    loan_id: String,
    request: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmitRequest {
    #[serde(default)]
    task_type_id: Option<String>,
    caller_idempotency_key: String,
    #[serde(default)]
    external_task_ref: Option<String>,
    goal: String,
    acceptance_contract: Value,
    #[serde(default = "empty_object")]
    context: Value,
    #[serde(default)]
    asset_bindings: Vec<LlmToolboxAssetBinding>,
    #[serde(default = "empty_object")]
    business_input: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetRequest {
    execution_ref: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListRequest {
    #[serde(default)]
    lifecycle_states: Vec<String>,
    #[serde(default)]
    terminal_dispositions: Vec<String>,
    #[serde(default = "default_list_limit")]
    limit: u64,
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelRequest {
    caller_idempotency_key: String,
    execution_ref: String,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PullRequest {
    #[serde(default)]
    execution_ref: Option<String>,
    #[serde(default = "default_report_limit")]
    limit: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AckRequest {
    caller_idempotency_key: String,
    report_ref: String,
    disposition: String,
    #[serde(default)]
    reason: Option<String>,
}

fn module_task_payload(
    operation: ModuleWorkbenchTaskOperation,
    request: Value,
) -> Result<(Value, Option<String>), &'static str> {
    use ModuleWorkbenchTaskOperation as Operation;
    let mut task_type = None;
    let mut payload = match operation {
        Operation::Submit => {
            let request: SubmitRequest = serde_json::from_value(request).map_err(|_| INVALID)?;
            // Task input snapshots need their own original module asset grant.
            // This adapter must not resolve them through component-user-data.
            if !request.asset_bindings.is_empty() {
                return Err("llm.workbench.module_input_not_bound");
            }
            task_type = request.task_type_id;
            json!({"caller_idempotency_key": request.caller_idempotency_key,
                "external_task_ref": request.external_task_ref, "task_port_ref": MODULE_TASK_PORT_REF,
                "goal": request.goal, "acceptance_contract": request.acceptance_contract,
                "context": request.context, "asset_bindings": [], "business_input": request.business_input})
        }
        Operation::Get => {
            let request: GetRequest = serde_json::from_value(request).map_err(|_| INVALID)?;
            json!({"execution_ref": request.execution_ref})
        }
        Operation::List => {
            let request: ListRequest = serde_json::from_value(request).map_err(|_| INVALID)?;
            json!({"lifecycle_states": request.lifecycle_states, "terminal_dispositions": request.terminal_dispositions,
                "limit": request.limit, "cursor": request.cursor})
        }
        Operation::Cancel => {
            let request: CancelRequest = serde_json::from_value(request).map_err(|_| INVALID)?;
            json!({"caller_idempotency_key": request.caller_idempotency_key,
                "execution_ref": request.execution_ref, "reason": request.reason})
        }
        Operation::TerminalReportPull => {
            let request: PullRequest = serde_json::from_value(request).map_err(|_| INVALID)?;
            json!({"execution_ref": request.execution_ref, "limit": request.limit})
        }
        Operation::TerminalReportAck => {
            let request: AckRequest = serde_json::from_value(request).map_err(|_| INVALID)?;
            json!({"caller_idempotency_key": request.caller_idempotency_key,
                "report_ref": request.report_ref, "disposition": request.disposition, "reason": request.reason})
        }
    };
    payload["schema_version"] = json!("2.0");
    payload["operation"] = json!(operation.standard_operation());
    Ok((payload, task_type))
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected: &str,
    version: u16,
    expected_version: u16,
    window: &WebviewWindow,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected || version != expected_version {
        return Err(INVALID);
    }
    if window.label() != "main" {
        return Err("llm.workbench.private_tool.owner_window_required");
    }
    request
        .trace
        .child(crate::ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

async fn task_command(
    app: AppHandle,
    window: WebviewWindow,
    request: CommandEnvelope<ModuleTaskCommand>,
    operation: ModuleWorkbenchTaskOperation,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = validate_request(
        &request,
        operation.command(),
        request.payload.contract_version,
        2,
        &window,
    )?;
    tauri::async_runtime::spawn_blocking(move || {
        let grant = app
            .state::<DesktopModuleLlmWorkbenchState>()
            .resolve(&request.payload.scope_ref)?;
        let result = grant.task_request(
            &app.state::<DesktopIdentityState>(),
            &app.state::<DesktopLlmWorkbenchState>(),
            operation,
            trace.clone(),
            request.payload.request,
        )?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| WORKER_UNAVAILABLE)?
}

macro_rules! module_task_command {
    ($name:ident, $operation:ident) => {
        #[tauri::command]
        pub(crate) async fn $name(
            app: AppHandle,
            window: WebviewWindow,
            request: CommandEnvelope<ModuleTaskCommand>,
        ) -> Result<CommandResponseEnvelope<Value>, &'static str> {
            task_command(
                app,
                window,
                request,
                ModuleWorkbenchTaskOperation::$operation,
            )
            .await
        }
    };
}

module_task_command!(module_llm_workbench_task_submit, Submit);
module_task_command!(module_llm_workbench_task_get, Get);
module_task_command!(module_llm_workbench_task_list, List);
module_task_command!(module_llm_workbench_task_cancel, Cancel);
module_task_command!(
    module_llm_workbench_terminal_report_pull,
    TerminalReportPull
);
module_task_command!(module_llm_workbench_terminal_report_ack, TerminalReportAck);

#[tauri::command]
pub(crate) async fn module_llm_workbench_private_tools_prepare(
    app: AppHandle,
    window: WebviewWindow,
    request: CommandEnvelope<ModulePrivateToolsPrepareCommand>,
) -> Result<CommandResponseEnvelope<PrivateToolLoanRegistration>, &'static str> {
    let trace = validate_request(
        &request,
        "module.llm_workbench.private_tools.prepare",
        request.payload.contract_version,
        1,
        &window,
    )?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let grant = app
            .state::<DesktopModuleLlmWorkbenchState>()
            .resolve(&request.payload.scope_ref)?;
        let registration = grant.prepare_private_tools(
            &identity,
            &app.state::<DesktopLlmWorkbenchState>(),
            &app.state::<DesktopPrivateToolState>(),
            &app.state::<DesktopPrivateToolWorkerAssets>(),
            &request.command_id,
            &request.payload.caller_idempotency_key,
            trace.clone(),
            request.payload.task_type_id.as_deref(),
        )?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, registration)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| WORKER_UNAVAILABLE)?
}

#[tauri::command]
pub(crate) async fn module_llm_workbench_private_task_submit(
    app: AppHandle,
    window: WebviewWindow,
    request: CommandEnvelope<ModulePrivateTaskSubmitCommand>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = validate_request(
        &request,
        "module.llm_workbench.private_tools.task_submit",
        request.payload.contract_version,
        1,
        &window,
    )?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let grant = app
            .state::<DesktopModuleLlmWorkbenchState>()
            .resolve(&request.payload.scope_ref)?;
        let (task, task_type) = module_task_payload(
            ModuleWorkbenchTaskOperation::Submit,
            request.payload.request,
        )?;
        grant.authorize(
            &identity,
            ModuleWorkbenchTaskOperation::Submit,
            task_type.as_deref(),
        )?;
        let result = app
            .state::<DesktopLlmWorkbenchState>()
            .module_task_request_with_private_tools(
                &app,
                &app.state::<DesktopPrivateToolState>(),
                &grant,
                &request.payload.loan_id,
                trace.clone(),
                task,
                task_type.as_deref(),
            )?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| WORKER_UNAVAILABLE)?
}

fn empty_object() -> Value {
    json!({})
}
fn default_list_limit() -> u64 {
    50
}
fn default_report_limit() -> u64 {
    50
}
fn valid_value(value: &str, limit: usize) -> bool {
    !value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}
fn valid_ref(value: &str, limit: usize) -> bool {
    valid_value(value, limit)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:@-".contains(&byte))
        && value.as_bytes()[0].is_ascii_alphanumeric()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn assert_unknown_cache_keeps_authority(error: &'static str) {
        let mut cache = ModuleSessionGrantCache::default();
        let calls = Cell::new(0);
        let result = cache.credential(|| {
            calls.set(calls.get() + 1);
            Err(error)
        });
        assert_eq!(
            result,
            Err(error),
            "the original registration error is unchanged"
        );
        assert!(matches!(
            &cache,
            ModuleSessionGrantCache::RegistrationUnknown
        ));
        assert_eq!(
            cache.cleanup_scope("module-scope:test"),
            Err(REGISTRATION_UNKNOWN)
        );
        let revoked = AtomicBool::new(false);
        let references = Mutex::new(BTreeSet::from(["original-loan".to_owned()]));
        assert_eq!(
            cache.finish_release(&revoked, &references),
            Err(REGISTRATION_UNKNOWN)
        );
        assert!(!revoked.load(Ordering::Acquire));
        assert!(references.lock().unwrap().contains("original-loan"));
        assert_eq!(
            cache.credential(|| {
                calls.set(calls.get() + 1);
                Ok("must-not-reregister".to_owned())
            }),
            Err(REGISTRATION_UNKNOWN)
        );
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn never_attempted_registration_allows_only_local_cleanup() {
        let mut cache = ModuleSessionGrantCache::default();
        assert_eq!(cache.cleanup_scope("module-scope:test"), Ok(None));
        let revoked = AtomicBool::new(false);
        let references = Mutex::new(BTreeSet::new());
        cache.finish_release(&revoked, &references).unwrap();
        assert!(revoked.load(Ordering::Acquire));
        assert!(matches!(&cache, ModuleSessionGrantCache::NeverAttempted));
    }

    #[test]
    fn lost_registration_reply_is_not_never_attempted_and_is_not_retried() {
        assert_unknown_cache_keeps_authority("sidecar.protocol_timed_out");
    }

    #[test]
    fn malformed_registration_reply_keeps_the_original_authority_unknown() {
        // The existing native registration closure rejects the malformed
        // receipt before returning a credential to this cache.
        assert_unknown_cache_keeps_authority("llm.workbench.response_invalid");
    }

    #[test]
    fn successful_registration_binds_once_and_releases_after_confirmation() {
        let mut cache = ModuleSessionGrantCache::default();
        let calls = Cell::new(0);
        let secret = format!("module-grant:{}", "a".repeat(64));
        assert_eq!(
            cache.credential(|| {
                calls.set(calls.get() + 1);
                Ok(secret.clone())
            }),
            Ok(secret.clone())
        );
        assert_eq!(
            cache.credential(|| {
                calls.set(calls.get() + 1);
                Ok("must-not-reregister".to_owned())
            }),
            Ok(secret.clone())
        );
        assert_eq!(calls.get(), 1);
        assert_eq!(
            cache.cleanup_scope("module-scope:test"),
            Ok(Some(
                json!({"scope_ref": "module-scope:test", "grant_ref": secret})
            ))
        );
        let revoked = AtomicBool::new(false);
        let references = Mutex::new(BTreeSet::from(["original-loan".to_owned()]));
        cache.finish_release(&revoked, &references).unwrap();
        assert!(revoked.load(Ordering::Acquire));
        assert!(references.lock().unwrap().is_empty());
    }

    #[test]
    fn module_scope_commands_cannot_deserialize_an_owner_or_declaration() {
        let request =
            json!({"contract_version": 2, "scope_ref": "module-scope:test", "request": {}});
        assert!(serde_json::from_value::<ModuleTaskCommand>(request.clone()).is_ok());
        for field in [
            "module_id",
            "instance_id",
            "owner",
            "declaration",
            "feature_slices",
        ] {
            let mut forged = request.clone();
            forged[field] = json!("forged");
            assert!(serde_json::from_value::<ModuleTaskCommand>(forged).is_err());
        }
        assert!(serde_json::from_value::<ModulePrivateToolsPrepareCommand>(json!({
            "contract_version": 1, "scope_ref": "module-scope:test", "caller_idempotency_key": "prepare",
            "declaration": {"packages": []}
        })).is_err());
    }

    #[test]
    fn module_declarations_are_finite_and_do_not_grant_control_or_legacy_run() {
        assert!(
            ModuleWorkbenchDeclaration::new(
                "yichen.modstore",
                "0.1",
                "declaration:mod-store-review:v1",
                &["llm.task.submit", "llm.task.get"],
                &["test.module.review.v1"],
                None
            )
            .is_ok()
        );
        for feature in [
            "llm.control.apply",
            "llm.run.submit",
            "llm.submit",
            "component.user_data.get",
        ] {
            assert!(
                ModuleWorkbenchDeclaration::new(
                    "yichen.modstore",
                    "0.1",
                    "declaration:test",
                    &[feature],
                    &[],
                    None
                )
                .is_err()
            );
        }
    }

    #[test]
    fn module_task_payload_preserves_the_standard_task_contract_without_component_identity() {
        let (task, task_type) = module_task_payload(ModuleWorkbenchTaskOperation::Submit, json!({
            "task_type_id": "test.module.review.v1", "caller_idempotency_key": "review-key",
            "goal": "Inspect the selected pending package", "acceptance_contract": {
                "summary": "Review the selected snapshot", "criteria": ["Return a bounded review"]}
        })).expect("standard payload");
        assert_eq!(task_type.as_deref(), Some("test.module.review.v1"));
        assert_eq!(task["task_port_ref"], MODULE_TASK_PORT_REF);
        assert_eq!(task["operation"], "llm.task.submit");
        for field in [
            "module_id",
            "component_id",
            "producer_binding",
            "task_type_id",
            "caller_scope",
        ] {
            assert!(task.get(field).is_none());
        }
        assert!(
            module_task_payload(
                ModuleWorkbenchTaskOperation::Submit,
                json!({
                    "caller_idempotency_key": "key", "goal": "Review", "acceptance_contract": {},
                    "caller_scope": {"module_id": "forged"}
                })
            )
            .is_err()
        );
        let (pull, _) = module_task_payload(
            ModuleWorkbenchTaskOperation::TerminalReportPull,
            json!({"execution_ref": "task:test", "limit": 1}),
        )
        .expect("pull");
        assert_eq!(pull["operation"], "llm.task.terminal-report.pull");
        assert_eq!(pull["execution_ref"], "task:test");
    }

    #[test]
    fn canonical_dispatch_attempt_retains_original_input_and_unmodified_result() {
        let (canonical, _) = module_task_payload(ModuleWorkbenchTaskOperation::Submit, json!({
            "caller_idempotency_key":"original-submit", "goal":"Original goal", "acceptance_contract":{},
            "context":{"source":"original"}, "business_input":{"pending_id":"pending:original"}
        })).unwrap();
        let response = json!({"schema_version":"2.0", "operation":"llm.task.submit.result", "admitted":true,
            "execution_ref":"task:original", "caller_idempotency_key":"original-submit"});
        let attempt = ModuleTaskDispatchAttempt::dispatch(canonical.clone(), |actual| {
            assert_eq!(actual, canonical);
            Ok(response.clone())
        });
        assert_eq!(attempt.canonical_request, canonical);
        assert_eq!(attempt.result, Ok(response));
        let not_dispatched = ModuleTaskDispatchAttempt::dispatch(canonical.clone(), |actual| {
            assert_eq!(actual, canonical);
            Err("llm.workbench.runtime_unavailable")
        });
        assert_eq!(
            not_dispatched.result,
            Err("llm.workbench.runtime_unavailable")
        );
        assert_eq!(not_dispatched.canonical_request, canonical);
    }

    #[test]
    fn canonical_ack_attempt_preserves_standard_schema_and_original_null_or_reason() {
        for reason in [None, Some("Original quarantine reason; do not infer it")] {
            let request = json!({"caller_idempotency_key":"original-ack", "report_ref":"report:original",
                "disposition":if reason.is_some() { "dropped" } else { "accepted" }, "reason":reason});
            let (canonical, task_type) =
                module_task_payload(ModuleWorkbenchTaskOperation::TerminalReportAck, request)
                    .unwrap();
            assert!(task_type.is_none());
            assert_eq!(canonical["schema_version"], "2.0");
            assert_eq!(canonical["operation"], "llm.task.terminal-report.ack");
            assert_eq!(canonical["reason"], json!(reason));
            assert!(canonical.as_object().unwrap().contains_key("reason"));
            let attempt = ModuleTaskDispatchAttempt::dispatch(canonical.clone(), |actual| {
                Ok(json!({"original":actual}))
            });
            assert_eq!(
                attempt.result.unwrap()["original"],
                attempt.canonical_request
            );
        }
    }
}
