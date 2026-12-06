//! Workbench's fixed private host route; never a native Sequence management API.

use super::{DesktopLlmWorkbenchState, FixedHostRoutes};
use crate::auth::DesktopIdentityState;
use crate::beichen::DesktopBeichenState;
use crate::beichen_workbench_delivery::BeichenTaskSkillScope;
use crate::browser_service::ConversationBrowserScope;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use yichen_contracts::SidecarHostRequest;
use yichen_managed_sidecar::{
    ManagedSidecarSequenceError, ManagedSidecarSequenceGatePort, ManagedSidecarSequenceOperation,
    ManagedSidecarSequencePort, ManagedSidecarRuntimeWitness,
};
use crate::module_llm_workbench::{AuthorizedModuleWorkbenchScope, ModuleWorkbenchTaskOperation, SequenceMcpTaskSelector};
use crate::private_tool_host::NativeSequenceMcpAttempt;

const ROUTE: &str = "llm-workbench-conversation-sequence";
const OPERATION: &str = "llm.workbench.sequence.external";
const WAIT: Duration = Duration::from_secs(2);
const MCP_ROUTE: &str = "llm-workbench-sequence-mcp";
const MCP_OPERATION: &str = "llm.workbench.sequence.mcp";
const MCP_GATE_ROUTE: &str = "beichen-workbench-sequence-mcp-authority";
const MCP_GATE_OPERATION: &str = "host.workbench.sequence.mcp_gate";
pub(super) const SKILL_ROUTE: &str = "llm-workbench-sequence-skill";
pub(super) const SKILL_OPERATION: &str = "llm.workbench.sequence.skill";
pub(super) const SKILL_DENIED: &str = "llm.workbench.sequence.skill_denied";
const EDIT_ROUTE: &str = "llm-workbench-sequence-edit";
const EDIT_OPERATION: &str = "llm.workbench.sequence.edit";
const EDIT_DENIED: &str = "beichen.sequence.edit_denied";
const DENIED: &str = "llm.workbench.sequence.mcp_denied";
const LOOKUP: &[&str] = &[
    "scope", "dispatch_id", "lease_id", "binding_sha256", "resource_sha256",
    "controller_request_sha256", "arguments_sha256", "source",
];

fn hex(value: &Value, length: usize) -> bool {
    value.as_str().is_some_and(|text| text.len() == length
        && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
}

struct ActiveSequenceEdit {
    scope: ConversationBrowserScope,
    executor: ManagedSidecarSequencePort,
    workbench: ManagedSidecarRuntimeWitness,
    recipient: ManagedSidecarSequenceGatePort,
    lease: Option<Value>,
    phase: u8,
    deadline: Instant,
}

#[derive(Default)]
pub(crate) struct NativeSequenceEditBroker(Mutex<HashMap<String, ActiveSequenceEdit>>);

struct SequenceEditDispatch<'a>(&'a NativeSequenceEditBroker, String);

impl Drop for SequenceEditDispatch<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.0.lock() {
            active.remove(&self.1);
        }
    }
}

impl NativeSequenceEditBroker {
    pub(crate) fn current(&self, dispatch: &str, identity: &DesktopIdentityState) -> bool {
        self.0.lock().is_ok_and(|active| active.get(dispatch).is_some_and(|binding|
            Instant::now() < binding.deadline && binding.workbench.is_current()
                && binding.executor.is_current() && binding.scope.check_live(identity).is_ok()))
    }

    pub(crate) fn checkpoint(&self, dispatch: &str, phase: &str, identity: &DesktopIdentityState)
        -> Result<(), &'static str>
    {
        let ordinal = match phase { "stage" => 0, "publish" => 1, _ => return Err(EDIT_DENIED) };
        let (recipient, lease) = {
            let mut active = self.0.lock().map_err(|_| EDIT_DENIED)?;
            let binding = active.get_mut(dispatch).filter(|binding|
                Instant::now() < binding.deadline && binding.workbench.is_current()
                    && binding.executor.is_current() && binding.phase == ordinal
                    && binding.scope.check_live(identity).is_ok()).ok_or(EDIT_DENIED)?;
            binding.phase += 1;
            (binding.recipient.clone(), binding.lease.clone().ok_or(EDIT_DENIED)?)
        };
        let challenge = crate::ipc::random_hex(16)?;
        let result = recipient.request_edit(json!({"lease_id":lease["lease_id"],
            "binding_sha256":lease["binding_sha256"], "phase":phase, "challenge_id":challenge}),
            Duration::from_millis(650)).map_err(|_| EDIT_DENIED)?;
        if result != json!({"state":"admitted", "challenge_id":challenge, "binding_sha256":lease["binding_sha256"]})
            || !self.current(dispatch, identity) {
            return Err(EDIT_DENIED);
        }
        Ok(())
    }

    fn check_packet(request: &SidecarHostRequest) -> Result<Value, &'static str> {
        if request.parent_request_id != EDIT_ROUTE || request.operation != EDIT_OPERATION {
            return Err(EDIT_DENIED);
        }
        let data = request.payload.as_object().ok_or(EDIT_DENIED)?;
        let apply = data.get("action").and_then(Value::as_str) == Some("apply");
        let lease_ok = data.get("lease").is_some_and(|value| value.as_object().is_some_and(|fields|
            fields.len() == 2 && fields.get("lease_id").is_some_and(|id| hex(id, 32))
                && fields.get("binding_sha256").is_some_and(|hash| hex(hash, 64))));
        if data.len() != 4 + usize::from(apply) || !data.contains_key("scope") || !data.get("arguments").is_some_and(Value::is_object)
            || data.get("preference_revision").and_then(Value::as_u64).is_none_or(|value| value >= 1 << 53)
            || apply != lease_ok
            || !matches!(data.get("action").and_then(Value::as_str), Some("inspect" | "prepare" | "authorize" | "apply" | "receipt"))
            || serde_json::to_vec(&request.payload).map_err(|_| EDIT_DENIED)?.len() > 48 * 1024 {
            return Err(EDIT_DENIED);
        }
        Ok(request.payload.clone())
    }

    fn dispatch(&self, app: &AppHandle, person_id: &str, worker: &str,
                workbench: &ManagedSidecarRuntimeWitness, recipient: &ManagedSidecarSequenceGatePort,
                request: &SidecarHostRequest) -> Result<Value, &'static str> {
        let mut payload = Self::check_packet(request)?;
        if !workbench.is_current() {
            return Err(EDIT_DENIED);
        }
        let scope: ConversationBrowserScope = serde_json::from_value(payload["scope"].clone()).map_err(|_| EDIT_DENIED)?;
        if scope.owner_person_id() != person_id {
            return Err(EDIT_DENIED);
        }
        let identity = app.state::<DesktopIdentityState>();
        scope.check_live(&identity)?;
        let beichen = app.state::<DesktopBeichenState>();
        let Some(executor) = beichen.workbench_sequence_port(person_id) else {
            return Ok(json!({"state":"unavailable"}));
        };
        let data = payload.as_object_mut().ok_or(EDIT_DENIED)?;
        let revision = data.remove("preference_revision").ok_or(EDIT_DENIED)?;
        let lease = data.remove("lease");
        let scope_data = data.get_mut("scope").and_then(Value::as_object_mut).ok_or(EDIT_DENIED)?;
        scope_data.insert("workbench_worker".to_owned(), json!(worker));
        scope_data.insert("preference_revision".to_owned(), revision);
        let apply = payload["action"] == "apply";
        let timeout = Duration::from_secs(3);
        let dispatch = if matches!(payload["action"].as_str(), Some("authorize" | "apply")) {
            let key = crate::ipc::random_hex(16)?;
            let mut active = self.0.lock().map_err(|_| EDIT_DENIED)?;
            if active.len() >= 8 {
                return Ok(json!({"state":"busy"}));
            }
            active.insert(key.clone(), ActiveSequenceEdit {
                scope: scope.clone(), executor: executor.clone(), workbench: workbench.clone(),
                recipient: recipient.clone(), lease, phase: 0, deadline: Instant::now() + Duration::from_secs(7),
            });
            payload.as_object_mut().ok_or(EDIT_DENIED)?.insert("dispatch_id".to_owned(), json!(key));
            Some(SequenceEditDispatch(self, key))
        } else {
            None
        };
        let result = if apply {
            let binding = dispatch.as_ref().ok_or(EDIT_DENIED)?;
            payload["action"] = json!("stage");
            let staged = request_mcp(&executor, ManagedSidecarSequenceOperation::Edit, payload.clone());
            if staged["state"] != "staged" {
                return Ok(if staged["state"] == "outcome_unknown" { json!({"state":"unavailable"}) } else { staged });
            }
            if !hex(&staged["stage_id"], 32) {
                return Err(EDIT_DENIED);
            }
            if self.checkpoint(&binding.1, "publish", &identity).is_err() {
                return Ok(json!({"state":"rejected", "code":EDIT_DENIED}));
            }
            let captured = identity.authenticated_interconnect_scope()?.ok_or(EDIT_DENIED)?;
            scope.check_viewer(&captured)?;
            payload["action"] = json!("commit");
            payload["arguments"]["stage_id"] = staged["stage_id"].clone();
            payload["arguments"]["issuer"] = staged["issuer"].clone();
            beichen.publish_sequence_edit_locked(&identity, &captured, &executor, &staged["issuer"], payload, timeout,
                || workbench.is_current() && recipient.is_current())?
        } else {
            request_mcp(&executor, ManagedSidecarSequenceOperation::Edit, payload)
        };
        drop(dispatch);
        scope.check_live(&identity)?;
        if !workbench.is_current() {
            return Err(EDIT_DENIED);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod sequence_edit_route_tests {
    use super::*;

    fn request(action: &str) -> SidecarHostRequest {
        let mut payload = json!({"action":action, "scope":{}, "arguments":{}, "preference_revision":0});
        if action == "apply" {
            payload["lease"] = json!({"lease_id":"0".repeat(32), "binding_sha256":"a".repeat(64)});
        }
        SidecarHostRequest {
            protocol_version: yichen_contracts::SIDECAR_PROTOCOL_VERSION,
            parent_request_id: EDIT_ROUTE.to_owned(),
            gateway_request_id: "fixture-gateway".to_owned(),
            operation: EDIT_OPERATION.to_owned(),
            payload,
        }
    }

    #[test]
    fn sequence_edit_native_route_does_not_accept_grant_or_native_proof_from_workbench() {
        for action in ["inspect", "prepare", "authorize", "apply", "receipt"] {
            assert!(NativeSequenceEditBroker::check_packet(&request(action)).is_ok());
        }
        for action in ["grant", "revoke", "set_caller_access", "read_persona", "workspace.write"] {
            assert_eq!(NativeSequenceEditBroker::check_packet(&request(action)), Err(EDIT_DENIED));
        }
        let mut spoof = request("apply");
        spoof.payload["dispatch_id"] = json!("0".repeat(32));
        assert_eq!(NativeSequenceEditBroker::check_packet(&spoof), Err(EDIT_DENIED));
        let mut wrong = request("apply");
        wrong.payload.as_object_mut().unwrap().remove("arguments");
        wrong.payload["wrong"] = json!({});
        assert_eq!(NativeSequenceEditBroker::check_packet(&wrong), Err(EDIT_DENIED));
        let mut arbitrary = request("apply");
        arbitrary.parent_request_id = "task-loan".to_owned();
        assert_eq!(NativeSequenceEditBroker::check_packet(&arbitrary), Err(EDIT_DENIED));
    }
}

pub(super) fn skill_dispatch(
    app: &AppHandle, person_id: &str, scope: Value, kind: &str,
    payload: Value,
) -> Result<Value, &'static str> {
    use ManagedSidecarSequenceOperation as Op;
    let required: &[&str] = match kind {
        "offer" => &[],
        "check" => &["pin"],
        "activate" => &["pin", "child_execution_id", "revision"],
        "read" => &["pin", "child_execution_id", "revision", "path", "start_line"],
        "terminal" => &["pin", "child_execution_id", "observation", "outcome", "composite", "provider_observation"],
        _ => return Err(SKILL_DENIED),
    };
    let mut data = payload.as_object().cloned().ok_or(SKILL_DENIED)?;
    if data.len() != required.len() || required.iter().any(|key| !data.contains_key(*key)) {
        return Err(SKILL_DENIED);
    }
    let operation = match kind {
        "offer" => Op::SkillOffer,
        "check" => Op::SkillCheck,
        "activate" => Op::SkillActivate,
        "read" => Op::SkillRead,
        "terminal" => Op::SkillTerminal,
        _ => return Err(SKILL_DENIED),
    };
    data.insert("scope".to_owned(), scope);
    let beichen = app.state::<DesktopBeichenState>();
    let Some(port) = beichen.workbench_sequence_port(person_id) else {
        return Ok(json!({"state":"unavailable"}));
    };
    Ok(match port.request(operation, Value::Object(data), WAIT) {
        Ok(result) => result,
        Err(_) => json!({"state":"unavailable"}),
    })
}

fn check_beichen_task_skill_identity(
    scope: &BeichenTaskSkillScope, identity: &DesktopIdentityState, owner: &str, worker: &str,
) -> Result<(), &'static str> {
    let current = identity.try_authenticated_interconnect_scope().map_err(|_| SKILL_DENIED)?
        .ok_or(SKILL_DENIED)?;
    if scope.owner_person_id != owner || scope.workbench_worker != worker
        || scope.owner_person_id != current.native.owner_person_id
        || scope.subject_id != current.native.native_principal_id
        || scope.workspace_id != current.native.personal_workspace_id
        || scope.identity_epoch != current.epoch
    {
        return Err(SKILL_DENIED);
    }
    Ok(())
}

#[cfg(all(test, windows))]
#[test]
fn beichen_task_skill_identity_does_not_follow_a_new_login() {
    use crate::component_user_data::loan::tests::NativeFixture;
    use yichen_contracts::{CommandEnvelope, IdentityLoginRequest, IdentityLogoutRequest};

    let fixture = NativeFixture::new();
    let identity = &fixture.identity;
    let login = &fixture.scope;
    let owner = login.native.owner_person_id.clone();
    let scope = BeichenTaskSkillScope {
        owner_person_id: owner.clone(), subject_id: login.native.native_principal_id.clone(),
        workspace_id: login.native.personal_workspace_id.clone(), identity_epoch: login.epoch.clone(),
        workbench_worker: "original:1".to_owned(), call_id: format!("call_{}", "1".repeat(32)),
    };
    assert!(check_beichen_task_skill_identity(&scope, identity, &owner, "original:1").is_ok());
    assert_eq!(check_beichen_task_skill_identity(&scope, identity, &owner, "replacement:1"), Err(SKILL_DENIED));
    identity.handle_logout(CommandEnvelope::new(crate::ipc::fresh_trace().unwrap(), "sequence-task-skill-logout",
        crate::auth::IDENTITY_LOGOUT_COMMAND, IdentityLogoutRequest {}).unwrap()).unwrap();
    assert_eq!(check_beichen_task_skill_identity(&scope, identity, &owner, "original:1"), Err(SKILL_DENIED));
    identity.handle_login(CommandEnvelope::new(crate::ipc::fresh_trace().unwrap(), "sequence-task-skill-login",
        crate::auth::IDENTITY_LOGIN_COMMAND, IdentityLoginRequest {
            account_name: "loan_fixture".to_owned(), passphrase: "Synthetic loan fixture passphrase".to_owned(),
        }).unwrap()).unwrap();
    let new_login = identity.try_authenticated_interconnect_scope().unwrap().unwrap();
    assert_eq!(new_login.native.owner_person_id, owner);
    assert_ne!(new_login.epoch, scope.identity_epoch);
    assert_eq!(check_beichen_task_skill_identity(&scope, identity, &owner, "original:1"), Err(SKILL_DENIED));
}

fn dispatch_workbench_skill(
    app: &AppHandle, owner: &str, worker: &str, witness: &ManagedSidecarRuntimeWitness,
    request: &SidecarHostRequest,
) -> Result<Value, &'static str> {
    if request.parent_request_id != SKILL_ROUTE || request.operation != SKILL_OPERATION || !witness.is_current() {
        return Err(SKILL_DENIED);
    }
    let mut payload = request.payload.as_object().cloned().ok_or(SKILL_DENIED)?;
    let kind = payload.remove("kind").and_then(|value| value.as_str().map(str::to_owned))
        .ok_or(SKILL_DENIED)?;
    let mut raw_scope = payload.remove("scope").ok_or(SKILL_DENIED)?;
    let identity = app.state::<DesktopIdentityState>();
    let result = if raw_scope.get("call_id").is_some() {
        let scope: BeichenTaskSkillScope = serde_json::from_value(raw_scope.clone()).map_err(|_| SKILL_DENIED)?;
        check_beichen_task_skill_identity(&scope, &identity, owner, worker)?;
        let settlement_only = kind == "terminal";
        if !app.state::<DesktopBeichenState>().check_workbench_task_skill_scope(&scope, settlement_only) {
            return Err(SKILL_DENIED);
        }
        check_beichen_task_skill_identity(&scope, &identity, owner, worker)?;
        if !witness.is_current() {
            return Err(SKILL_DENIED);
        }
        let result = skill_dispatch(app, owner, raw_scope, &kind, Value::Object(payload))?;
        check_beichen_task_skill_identity(&scope, &identity, owner, worker)?;
        result
    } else {
        let scope: ConversationBrowserScope = serde_json::from_value(raw_scope.clone()).map_err(|_| SKILL_DENIED)?;
        if scope.owner_person_id() != owner {
            return Err(SKILL_DENIED);
        }
        scope.check_live(&identity)?;
        raw_scope.as_object_mut().ok_or(SKILL_DENIED)?
            .insert("workbench_worker".to_owned(), json!(worker));
        let result = skill_dispatch(app, owner, raw_scope, &kind, Value::Object(payload))?;
        scope.check_live(&identity)?;
        result
    };
    if !witness.is_current() {
        return Err(SKILL_DENIED);
    }
    Ok(result)
}

struct InteractiveMcpMount {
    scope: ConversationBrowserScope,
    lookup: Value,
    recipient: ManagedSidecarSequenceGatePort,
    executor: ManagedSidecarSequencePort,
    expires: Instant,
    phase: u8,
}

struct TaskMcpMount {
    lookup: Value,
    executor: ManagedSidecarSequencePort,
    attempt: Arc<NativeSequenceMcpAttempt>,
    original: AuthorizedModuleWorkbenchScope,
    task_type: String,
}

#[derive(Default)]
pub(crate) struct NativeSequenceMcpBroker {
    mounts: Mutex<HashMap<String, InteractiveMcpMount>>,
    tasks: Mutex<HashMap<String, Arc<TaskMcpMount>>>,
}

impl NativeSequenceMcpBroker {
    fn dispatch_interactive(
        &self, app: &AppHandle, request: &SidecarHostRequest, person_id: &str, worker: &str,
        recipient: &ManagedSidecarSequenceGatePort,
    ) -> Result<Value, &'static str> {
        use ManagedSidecarSequenceOperation as Op;
        if request.parent_request_id != MCP_ROUTE || request.operation != MCP_OPERATION || !recipient.is_current() {
            return Err(DENIED);
        }
        let mut payload = request.payload.as_object().cloned().ok_or(DENIED)?;
        let kind = payload.remove("kind").and_then(|value| value.as_str().map(str::to_owned)).ok_or(DENIED)?;
        let required: Vec<_> = match kind.as_str() {
            "offer" => vec!["scope", "package_id"],
            "submit" => LOOKUP.iter().copied().chain(["package_id", "arguments"]).collect(),
            "read" | "cancel" | "ack" => LOOKUP.to_vec(),
            "recover" => vec!["scope", "dispatch_id", "controller_request_sha256"],
            _ => return Err(DENIED),
        };
        if payload.len() != required.len() || required.iter().any(|key| !payload.contains_key(*key)) {
            return Err(DENIED);
        }
        let raw_scope = payload.get_mut("scope").ok_or(DENIED)?;
        let scope: ConversationBrowserScope = serde_json::from_value(raw_scope.clone()).map_err(|_| DENIED)?;
        if scope.owner_person_id() != person_id {
            return Err(DENIED);
        }
        let identity = app.state::<DesktopIdentityState>();
        scope.check_live(&identity)?;
        raw_scope.as_object_mut().ok_or(DENIED)?
            .insert("workbench_worker".to_owned(), Value::String(worker.to_owned()));
        if kind == "offer" && payload.get("package_id").is_some_and(Value::is_null) {
            let result = super::conversation_transport::read_sequence_catalog(app, person_id, "mcp",
                &request.gateway_request_id, WAIT, Value::Object(payload),
                || scope.check_live(&identity).is_ok() && recipient.is_current());
            if result.is_err() {
                scope.check_live(&identity)?;
                if !recipient.is_current() { return Err(DENIED); }
            }
            return Ok(mcp_reply(result));
        }
        let beichen = app.state::<DesktopBeichenState>();
        let Some(executor) = beichen.workbench_sequence_port(person_id) else {
            return Ok(json!({"state":"unavailable"}));
        };
        if kind == "offer" || kind == "recover" {
            if kind == "recover" && (!hex(&payload["dispatch_id"], 32) || !hex(&payload["controller_request_sha256"], 64)) {
                return Err(DENIED);
            }
            let result = request_mcp(&executor, if kind == "recover" { Op::McpRecover } else { Op::McpOffer }, Value::Object(payload));
            scope.check_live(&identity)?;
            return if recipient.is_current() { Ok(result) } else { Err(DENIED) };
        }
        if payload.get("source") != Some(&json!("interactive"))
            || !LOOKUP[1..7].iter().all(|key| payload.get(*key).is_some_and(|value|
                hex(value, if *key == "dispatch_id" { 32 } else { 64 })))
        {
            return Err(DENIED);
        }
        let lease_id = payload["lease_id"].as_str().ok_or(DENIED)?.to_owned();
        let lookup = Value::Object(LOOKUP.iter().map(|key| ((*key).to_owned(), payload[*key].clone())).collect());
        {
            let mut mounts = self.mounts.lock().map_err(|_| DENIED)?;
            let now = Instant::now();
            mounts.retain(|_, item| item.expires > now && item.recipient.is_current());
            if let Some(current) = mounts.get(&lease_id) {
                if kind == "submit" || current.lookup != lookup || !current.recipient.is_same_worker(recipient)
                    || (kind != "read" && !current.executor.is_same_worker(&executor)) {
                    return Err(DENIED);
                }
            } else if kind == "submit" && mounts.len() < 32 {
                mounts.insert(lease_id.clone(), InteractiveMcpMount {
                    scope: scope.clone(), lookup, recipient: recipient.clone(), executor: executor.clone(),
                    expires: now + Duration::from_secs(300), phase: 0,
                });
            } else {
                return Ok(json!({"state":"unavailable"}));
            }
        }
        let operation = match kind.as_str() {
            "submit" => Op::McpSubmit,
            "read" => Op::McpRead,
            "cancel" => Op::McpCancel,
            "ack" => Op::McpAck,
            _ => return Err(DENIED),
        };
        let result = request_mcp(&executor, operation, Value::Object(payload));
        if (kind == "submit" && matches!(result["state"].as_str(), Some("unavailable" | "busy" | "rejected")))
            || (kind == "ack" && result["state"] == "acknowledged")
        {
            self.mounts.lock().map_err(|_| DENIED)?.remove(&lease_id);
        }
        scope.check_live(&identity)?;
        if !recipient.is_current() {
            return Err(DENIED);
        }
        Ok(result)
    }

    pub(crate) fn checkpoint(
        &self, app: &AppHandle, request: &SidecarHostRequest, executor: &ManagedSidecarSequencePort,
    ) -> Result<Value, String> {
        if request.parent_request_id != MCP_GATE_ROUTE || request.operation != MCP_GATE_OPERATION || !executor.is_current() {
            return Err(DENIED.to_owned());
        }
        if request.payload["source"] == "task" {
            return self.check_task(app, &request.payload, executor).map_err(str::to_owned);
        }
        self.check_interactive(app, &request.payload, executor).map_err(str::to_owned)
    }

    pub(crate) fn verify_task_selector(
        &self, app: &AppHandle, original: &AuthorizedModuleWorkbenchScope, task_type: &str,
        selector: &SequenceMcpTaskSelector, binding: &crate::private_tool_host::PrivateToolBinding,
        loan_wire: &Value,
    ) -> Result<(), &'static str> {
        let identity = app.state::<DesktopIdentityState>();
        original.ensure_current(&identity, ModuleWorkbenchTaskOperation::Submit, Some(task_type))?;
        let executor = app.state::<DesktopBeichenState>().workbench_sequence_port(original.person_id()).ok_or(DENIED)?;
        let response = request_mcp(&executor, ManagedSidecarSequenceOperation::McpOffer,
            json!({"scope": original.sequence_mcp_task_scope(), "package_id": selector.package_id}));
        let offered = &response["offer"];
        if response["state"] != "available" || offered["package_id"] != selector.package_id
            || offered["resource_sha256"] != selector.resource_sha256
        {
            return Err(DENIED);
        }
        let tools = loan_wire["packages"].as_array().ok_or(DENIED)?.iter()
            .find(|package| package["manifest"]["package_id"] == binding.package_id
                && package["manifest"]["package_digest"] == binding.package_digest)
            .and_then(|package| package["manifest"]["tools"].as_array()).ok_or(DENIED)?;
        let tool = tools.iter().find(|item| item["handler_ref"] == binding.handler_ref
            && item["host_operation"] == "sequence.mcp.execute").ok_or(DENIED)?;
        let minimum = offered["timeout_seconds"].as_f64().ok_or(DENIED)? * 1000.0 + 4000.0;
        if tool["argument_schema"] != offered["input_schema"]
            || (tool["timeout_ms"].as_u64().ok_or(DENIED)? as f64) < minimum
        {
            return Err(DENIED);
        }
        original.ensure_current(&identity, ModuleWorkbenchTaskOperation::Submit, Some(task_type))
    }

    pub(crate) fn task_monitoring_alerts(
        &self, app: &AppHandle, original: &AuthorizedModuleWorkbenchScope,
        task_type: &str, selector: &SequenceMcpTaskSelector,
    ) -> Result<Value, &'static str> {
        let identity = app.state::<DesktopIdentityState>();
        original.ensure_current(&identity, ModuleWorkbenchTaskOperation::Submit, Some(task_type))?;
        let executor = app.state::<DesktopBeichenState>()
            .workbench_sequence_port(original.person_id()).ok_or(DENIED)?;
        let result = request_mcp(&executor, ManagedSidecarSequenceOperation::McpOffer,
            json!({"scope": original.sequence_mcp_task_scope(), "package_id": selector.package_id}));
        original.ensure_current(&identity, ModuleWorkbenchTaskOperation::Submit, Some(task_type))?;
        if !executor.is_current() {
            return Err(DENIED);
        }
        let alerts = if result["state"] == "available"
            && result["offer"]["package_id"] == selector.package_id
            && result["offer"]["resource_sha256"] == selector.resource_sha256
        {
            result["monitoring_alerts"].as_str().filter(|value| value.chars().count() <= 1800).unwrap_or("")
        } else {
            ""
        };
        Ok(json!({"monitoring_alerts": alerts}))
    }

    pub(crate) fn dispatch_task(
        &self, app: &AppHandle, original: AuthorizedModuleWorkbenchScope, task_type: String,
        selector: SequenceMcpTaskSelector, attempt: NativeSequenceMcpAttempt,
    ) -> Result<(), String> {
        self.run_task(app, original, task_type, selector, attempt).map_err(str::to_owned)
    }

    fn run_task(
        &self, app: &AppHandle, original: AuthorizedModuleWorkbenchScope, task_type: String,
        selector: SequenceMcpTaskSelector, attempt: NativeSequenceMcpAttempt,
    ) -> Result<(), &'static str> {
        use ManagedSidecarSequenceOperation as Op;
        let identity = app.state::<DesktopIdentityState>();
        original.authorize(&identity, ModuleWorkbenchTaskOperation::Submit, Some(&task_type))?;
        if attempt.resource_sha256() != selector.resource_sha256 {
            return Err(DENIED);
        }
        let executor = app.state::<DesktopBeichenState>().workbench_sequence_port(original.person_id()).ok_or(DENIED)?;
        let request = attempt.request();
        let token = attempt.dispatch_token().to_owned();
        let deadline = Instant::now() + Duration::from_millis(request.timeout_ms.min(190_000));
        let scope = original.sequence_mcp_task_scope();
        let binding = json!([scope, attempt.dispatch_id(), request.request_sha256,
            request.controller_request_sha256, selector.resource_sha256]);
        let binding_sha256 = format!("{:x}", Sha256::digest(serde_json::to_vec(&binding).map_err(|_| DENIED)?));
        let lookup = json!({
            "scope": scope, "dispatch_id": crate::ipc::random_hex(16)?, "source":"task",
            "lease_id": token, "binding_sha256": binding_sha256, "resource_sha256": selector.resource_sha256,
            // The original request SHA binds canonical Task args and full controller identity.
            "controller_request_sha256": request.controller_request_sha256, "arguments_sha256": request.request_sha256,
        });
        let mut payload = lookup.as_object().cloned().ok_or(DENIED)?;
        payload.insert("package_id".to_owned(), json!(selector.package_id));
        payload.insert("arguments".to_owned(), request.arguments.clone());
        payload.insert("task_measurement".to_owned(), json!({"attempt_ref": request.attempt_ref, "generation": request.generation}));
        let mount = Arc::new(TaskMcpMount {
            lookup: lookup.clone(), executor: executor.clone(), attempt: Arc::new(attempt), original, task_type,
        });
        {
            let mut mounts = self.tasks.lock().map_err(|_| DENIED)?;
            if mounts.len() >= 32 || mounts.contains_key(&token) {
                return Err(DENIED);
            }
            mounts.insert(token.clone(), Arc::clone(&mount));
        }
        let result = (|| {
            let mut reply = request_mcp(&executor, Op::McpSubmit, Value::Object(payload));
            let mut cancel_sent = false;
            let mut settle_until = deadline;
            while matches!(reply["state"].as_str(), Some("accepted" | "running" | "busy" | "outcome_unknown")) {
                if !executor.is_current() { return Err(DENIED); }
                if Instant::now() >= settle_until {
                    if cancel_sent { return Err(DENIED); }
                    cancel_sent = true;
                    settle_until = Instant::now() + Duration::from_secs(10);
                    reply = request_mcp(&executor, Op::McpCancel, lookup.clone());
                    continue;
                }
                if reply["state"] == "outcome_unknown" && cancel_sent { return Err(DENIED); }
                std::thread::sleep(Duration::from_millis(125));
                reply = request_mcp(&executor, Op::McpRead, lookup.clone());
            }
            if reply["state"] != "task_completed" || !reply["result"].is_object() {
                return Err(DENIED);
            }
            mount.attempt.submit_result(reply["result"].clone())?;
            let _ = request_mcp(&executor, Op::McpAck, lookup);
            Ok(())
        })();
        self.tasks.lock().map_err(|_| DENIED)?.remove(&token);
        result
    }

    fn check_task(
        &self, app: &AppHandle, payload: &Value, executor: &ManagedSidecarSequencePort,
    ) -> Result<Value, &'static str> {
        let mut fields = payload.as_object().cloned().ok_or(DENIED)?;
        let challenge = fields.remove("challenge_id").filter(|value| hex(value, 32)).ok_or(DENIED)?;
        let phase = fields.remove("phase").ok_or(DENIED)?;
        let lookup = Value::Object(fields);
        let token = lookup["lease_id"].as_str().ok_or(DENIED)?;
        let mount = self.tasks.lock().map_err(|_| DENIED)?.get(token).cloned().ok_or(DENIED)?;
        if mount.lookup != lookup || !executor.is_same_worker(&mount.executor) || !executor.is_current() {
            return Err(DENIED);
        }
        let identity = app.state::<DesktopIdentityState>();
        // The caller's original business owner, not mere current native identity.
        let current = mount.original.native_private_caller(&identity, Some(&mount.task_type))?;
        let actor = current.native_scope();
        if actor != mount.attempt.caller() {
            return Err(DENIED);
        }
        let digest = lookup["resource_sha256"].as_str().ok_or(DENIED)?;
        match phase.as_str() {
            Some("pre_connect") => mount.attempt.checkpoint_before_connect(actor, digest)?,
            Some("business_call") => { mount.attempt.claim_first_call_tool(actor, digest)?; }
            _ => return Err(DENIED),
        }
        mount.original.ensure_current(&identity, ModuleWorkbenchTaskOperation::Submit, Some(&mount.task_type))?;
        Ok(json!({"state":"admitted", "challenge_id":challenge, "binding_sha256":lookup["binding_sha256"]}))
    }

    fn check_interactive(
        &self, app: &AppHandle, payload: &Value, executor: &ManagedSidecarSequencePort,
    ) -> Result<Value, &'static str> {
        let mut fields = payload.as_object().cloned().ok_or(DENIED)?;
        let challenge = fields.remove("challenge_id").filter(|value| hex(value, 32)).ok_or(DENIED)?;
        let phase = fields.remove("phase").ok_or(DENIED)?;
        let ordinal = match phase.as_str() {
            Some("pre_connect") => 0,
            Some("business_call") => 1,
            _ => return Err(DENIED),
        };
        let lookup = Value::Object(fields);
        let lease_id = lookup["lease_id"].as_str().ok_or(DENIED)?;
        let identity = app.state::<DesktopIdentityState>();
        let (scope, recipient) = {
            let mut mounts = self.mounts.lock().map_err(|_| DENIED)?;
            let mount = mounts.get_mut(lease_id).ok_or(DENIED)?;
            if mount.lookup != lookup || mount.expires <= Instant::now()
                || mount.phase != ordinal || !mount.executor.is_same_worker(executor)
                || !mount.recipient.is_current() || !executor.is_current()
            {
                return Err(DENIED);
            }
            // Missing or indeterminate replies consume the phase; no retry.
            mount.phase += 1;
            (mount.scope.clone(), mount.recipient.clone())
        };
        scope.check_live(&identity)?;
        let response = recipient.request(json!({
            "lease_id":lease_id, "binding_sha256":lookup["binding_sha256"],
            "resource_sha256":lookup["resource_sha256"], "arguments_sha256":lookup["arguments_sha256"],
            "controller_request_sha256":lookup["controller_request_sha256"],
            "phase":phase, "challenge_id":challenge,
        }), Duration::from_millis(650)).map_err(|_| DENIED)?;
        scope.check_live(&identity)?;
        if !executor.is_current() || !recipient.is_current() || response != json!({
            "state":"admitted", "challenge_id":challenge, "binding_sha256":lookup["binding_sha256"],
        }) {
            return Err(DENIED);
        }
        Ok(response)
    }
}

fn request_mcp(executor: &ManagedSidecarSequencePort, operation: ManagedSidecarSequenceOperation, payload: Value) -> Value {
    mcp_reply(executor.request(operation, payload, WAIT))
}

fn mcp_reply(result: Result<Value, ManagedSidecarSequenceError>) -> Value {
    match result {
        Ok(result) => result,
        Err(ManagedSidecarSequenceError::Busy) => json!({"state":"busy"}),
        Err(ManagedSidecarSequenceError::Unavailable) => json!({"state":"unavailable"}),
        Err(ManagedSidecarSequenceError::InvalidRequest) => json!({"state":"rejected"}),
        Err(ManagedSidecarSequenceError::OutcomeUnknown) => json!({"state":"outcome_unknown"}),
    }
}

fn action_and_keys(kind: &str) -> Option<(ManagedSidecarSequenceOperation, &'static [&'static str])> {
    use ManagedSidecarSequenceOperation as Op;
    const LOOKUP: &[&str] = &["scope", "call_id", "attempt_ref", "controller_request_sha256"];
    match kind {
        "discover" => Some((Op::Discover, &["scope"])),
        "submit" => Some((Op::Submit, &["scope", "call_id", "attempt_ref", "controller_request_sha256",
            "grant_id", "pin", "protocol_id", "arguments"])),
        "read" => Some((Op::Read, LOOKUP)),
        "cancel" => Some((Op::Cancel, LOOKUP)),
        "chunk" => Some((Op::Chunk, &["scope", "call_id", "attempt_ref", "controller_request_sha256",
            "artifact_ref", "offset", "length"])),
        "ack" => Some((Op::Ack, &["scope", "call_id", "attempt_ref", "controller_request_sha256", "artifacts"])),
        _ => None,
    }
}

impl DesktopLlmWorkbenchState {
    pub(super) fn register_workbench_sequence_route(
        &self, routes: &mut FixedHostRoutes<'_>, person_id: &str, manager_ref: &str,
    ) -> Result<(), &'static str> {
        let app = self.browser_service_app.lock().map_err(|_| "llm.workbench.state_unavailable")?
            .clone().ok_or("llm.workbench.state_unavailable")?;
        let witness = routes.manager.worker_generation_witness();
        let worker = format!("{}:{}", manager_ref, witness.worker_generation());
        let recipient = routes.manager.workbench_sequence_gate_port();
        if cfg!(windows) && recipient.is_none() { return Err("llm.workbench.sequence.route_unavailable"); }
        if let Some(recipient) = recipient.clone() {
            let app = app.clone();
            let owner = person_id.to_owned();
            let worker = worker.clone();
            let witness = witness.clone();
            routes.conversation(EDIT_ROUTE, move |request| {
                app.state::<NativeSequenceEditBroker>().dispatch(&app, &owner, &worker, &witness, &recipient, request)
                    .map_err(str::to_owned)
            }).map_err(|_| EDIT_DENIED)?;
        }
        {
            let app = app.clone();
            let owner = person_id.to_owned();
            let worker = worker.clone();
            let witness = witness.clone();
            routes.conversation(SKILL_ROUTE, move |request| {
                dispatch_workbench_skill(&app, &owner, &worker, &witness, request).map_err(str::to_owned)
            }).map_err(|_| SKILL_DENIED)?;
        }
        if let Some(recipient) = recipient {
            let app = app.clone();
            let owner = person_id.to_owned();
            let mcp_worker = worker.clone();
            routes.conversation(MCP_ROUTE, move |request| {
                app.state::<NativeSequenceMcpBroker>().dispatch_interactive(&app, request, &owner, &mcp_worker, &recipient)
                    .map_err(str::to_owned)
            }).map_err(|_| "llm.workbench.sequence.mcp_route_unavailable")?;
        }
        let person_id = person_id.to_owned();
        routes.conversation(ROUTE, move |request| {
            let invalid = "llm.workbench.sequence.request_invalid";
            if request.parent_request_id != ROUTE || request.operation != OPERATION || !witness.is_current() {
                return Err(invalid.to_owned());
            }
            let mut payload = request.payload.as_object().cloned().ok_or(invalid.to_owned())?;
            let kind = payload.remove("kind").and_then(|value| value.as_str().map(str::to_owned))
                .ok_or(invalid.to_owned())?;
            let (operation, keys) = action_and_keys(&kind).ok_or(invalid.to_owned())?;
            if payload.len() != keys.len() || keys.iter().any(|key| !payload.contains_key(*key)) {
                return Err(invalid.to_owned());
            }
            let raw_scope = payload.get_mut("scope").ok_or(invalid.to_owned())?;
            let scope: ConversationBrowserScope = serde_json::from_value(raw_scope.clone())
                .map_err(|_| invalid.to_owned())?;
            if scope.owner_person_id() != person_id {
                return Err("llm.workbench.sequence.scope_denied".to_owned());
            }
            let identity = app.state::<DesktopIdentityState>();
            scope.check_live(&identity).map_err(str::to_owned)?;
            raw_scope.as_object_mut().ok_or(invalid.to_owned())?
                .insert("workbench_worker".to_owned(), Value::String(worker.clone()));
            let beichen = app.state::<DesktopBeichenState>();
            let Some(port) = beichen.workbench_sequence_port(&person_id) else {
                return Ok(json!({"state":"unavailable"}));
            };
            let result = match port.request(operation, Value::Object(payload), WAIT) {
                Ok(result) => result,
                Err(ManagedSidecarSequenceError::Busy) => json!({"state":"busy"}),
                Err(ManagedSidecarSequenceError::Unavailable) => json!({"state":"unavailable"}),
                Err(ManagedSidecarSequenceError::InvalidRequest) => json!({"state":"rejected"}),
                Err(ManagedSidecarSequenceError::OutcomeUnknown) => json!({"state":"outcome_unknown"}),
            };
            if !witness.is_current() {
                return Err("llm.workbench.worker_generation_changed".to_owned());
            }
            scope.check_live(&identity).map_err(str::to_owned)?;
            Ok(result)
        }).map_err(|_| "llm.workbench.sequence.route_unavailable")
    }
}
