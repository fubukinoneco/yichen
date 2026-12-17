use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use yichen_contracts::SidecarHostRequest;
use yichen_managed_sidecar::{ManagedSidecarRuntimeWitness, ManagedSidecarSequencePort};

use super::{XingshiCognitionReaderBinding, bound_owner_governance, workbench_software_core_is_current};
use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::llm_workbench::DesktopLlmWorkbenchState;
use crate::mode::DesktopModeState;

pub(super) const OPERATION: &str = "beichen.connector_ingress_host.autonomous_tool_execute";
pub(super) const DENIED: &str = "conversation.framework.beichen_control_denied";
const TOOL_GROUP: &str = "beichen.tools.workbench_control";
const CHECK_BUDGET: Duration = Duration::from_secs(1);

pub(super) struct AutonomousToolHost {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    worker: ManagedSidecarRuntimeWitness,
    port: ManagedSidecarSequencePort,
    reader: Arc<Mutex<Option<XingshiCognitionReaderBinding>>>,
}

fn valid_ref(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn request_ref<'a>(parent: &str, request: &'a SidecarHostRequest) -> Result<&'a str, &'static str> {
    if request.parent_request_id != parent || request.operation != OPERATION {
        return Err(DENIED);
    }
    request.payload.as_object().filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("invocation_ref")).and_then(Value::as_str)
        .filter(|value| valid_ref(value)).ok_or(DENIED)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TakenTool {
    current: bool,
    tool_group: String,
    session_id: String,
    command: Value,
    registered_owner: Value,
}

impl TakenTool {
    fn from_reply(reply: Value) -> Result<(Self, Option<bound_owner_governance::ExpectedBinding>), &'static str> {
        let mut proof: Self = serde_json::from_value(reply).map_err(|_| DENIED)?;
        if !proof.current || proof.tool_group != TOOL_GROUP || !valid_ref(&proof.session_id)
            || !proof.command.is_object() || proof.command.get("approval").is_some()
        {
            return Err(DENIED);
        }
        let registration = match proof.registered_owner.take() {
            Value::Null => None,
            payload => Some(bound_owner_governance::ExpectedBinding::from_payload(payload).map_err(|_| DENIED)?),
        };
        Ok((proof, registration))
    }
}

// Only the installed host can construct this from a one-time admission on the
// same worker. It is not a renderer, model, connector, or human approval flag.
#[derive(Clone)]
pub(crate) struct AutonomousToolInvocation {
    invocation_ref: String,
    port: ManagedSidecarSequencePort,
    registration: Option<Arc<bound_owner_governance::ExpectedBinding>>,
    reader: Arc<Mutex<Option<XingshiCognitionReaderBinding>>>,
}

impl AutonomousToolInvocation {
    pub(crate) fn transport_is_current(&self) -> bool { self.port.is_current() }

    fn registration_is_current(&self, scope: &AuthenticatedInterconnectScope) -> bool {
        self.registration.as_ref().is_none_or(|expected| bound_owner_governance::read_current(
            expected, &self.reader, &scope.native.owner_person_id, &scope.native,
        ).is_ok_and(|facts| facts["allowed"] == true))
    }

    pub(crate) fn effect_is_current(&self, scope: &AuthenticatedInterconnectScope) -> bool {
        self.port.check_beichen_autonomous_tool(&self.invocation_ref, false, CHECK_BUDGET)
            .is_ok_and(is_live_reply) && self.registration_is_current(scope) && self.transport_is_current()
    }
}

fn is_live_reply(reply: Value) -> bool { reply == json!({"current": true}) }

impl AutonomousToolHost {
    pub(super) fn capture(app: &AppHandle, installed_person: &str, worker: ManagedSidecarRuntimeWitness,
        port: ManagedSidecarSequencePort, reader: Arc<Mutex<Option<XingshiCognitionReaderBinding>>>,
    ) -> Option<Self> {
        let scope = app.try_state::<DesktopIdentityState>()?.authenticated_interconnect_scope().ok().flatten()
            .filter(|scope| scope.native.owner_person_id == installed_person)?;
        Some(Self { app: app.clone(), scope, worker, port, reader })
    }

    pub(super) fn dispatch(&self, parent: &str, request: &SidecarHostRequest) -> Result<Value, &'static str> {
        let invocation_ref = request_ref(parent, request)?;
        let mode = self.app.try_state::<DesktopModeState>().ok_or(DENIED)?;
        if !self.worker.is_current() || !self.port.is_current() || crate::ensure_personal_beichen_available(&mode).is_err() {
            return Err(DENIED);
        }
        let scope = self.app.try_state::<DesktopIdentityState>().ok_or(DENIED)?
            .try_authenticated_interconnect_scope()?.filter(|scope| same_installed_scope(&self.scope, scope)).ok_or(DENIED)?;
        let (proof, registration) = TakenTool::from_reply(self.port.check_beichen_autonomous_tool(
            invocation_ref, true, CHECK_BUDGET).map_err(|_| DENIED)?)?;
        let invocation = AutonomousToolInvocation { invocation_ref: invocation_ref.to_owned(), port: self.port.clone(),
            registration: registration.map(Arc::new), reader: Arc::clone(&self.reader) };
        if !invocation.registration_is_current(&scope) { return Err(DENIED); }

        let person = scope.native.owner_person_id.clone();
        let workspace = scope.native.personal_workspace_id.clone();
        let reader = Arc::clone(&self.reader);
        self.app.try_state::<DesktopLlmWorkbenchState>().ok_or(DENIED)?.beichen_autonomous_conversation_control(
            &self.app, &scope, &self.worker, invocation, &proof.session_id, proof.command,
            move || workbench_software_core_is_current(&reader, &person, &workspace, false),
        )
    }
}

fn same_installed_scope(installed: &AuthenticatedInterconnectScope, live: &AuthenticatedInterconnectScope) -> bool {
    installed.epoch == live.epoch && installed.native.owner_person_id == live.native.owner_person_id
        && installed.native.native_principal_id == live.native.native_principal_id
        && installed.native.personal_workspace_id == live.native.personal_workspace_id
        && installed.identity_public_key == live.identity_public_key && installed.device_public_key == live.device_public_key
}

#[cfg(test)]
mod tests {
    use super::*;

    const REF: &str = "32a90b68fc4e751832a90b68fc4e7518";

    fn response(registered_owner: Value) -> Value {
        json!({"current":true, "tool_group":TOOL_GROUP, "session_id":REF,
            "command":{"action":"cards", "arguments":{}, "operation_id":REF}, "registered_owner":registered_owner})
    }

    #[test]
    fn autonomous_tool_admission_only_accepts_exact_private_parent_and_ref() {
        let mut request = SidecarHostRequest { protocol_version: yichen_contracts::SIDECAR_PROTOCOL_VERSION,
            parent_request_id: "private-parent".into(), gateway_request_id: "request-1".into(),
            operation: OPERATION.into(), payload: json!({"invocation_ref":REF}) };
        yichen_contracts::SidecarOutboundFrame::HostRequest(request.clone()).validate().unwrap();
        assert_eq!(request_ref("private-parent", &request), Ok(REF));
        assert_eq!(request_ref("old-main-window", &request), Err(DENIED));
        request.payload["command"] = json!({"action":"decide"});
        assert_eq!(request_ref("private-parent", &request), Err(DENIED));
        request.payload = json!({"invocation_ref":"not-a-ref"});
        assert_eq!(request_ref("private-parent", &request), Err(DENIED));
    }

    #[test]
    fn autonomous_tool_admission_requires_exact_runtime_projection_and_never_downgrades_registration() {
        assert!(TakenTool::from_reply(response(Value::Null)).unwrap().1.is_none());
        let registration = json!({"owner_id":"owner", "workspace_id":"workspace", "native_principal_id":"native",
            "person_id":"PID_A", "permission_group_id":"PGR_A", "minimum_governance_revision":2, "permission":"workspace.write"});
        assert!(TakenTool::from_reply(response(registration)).unwrap().1.is_some());
        assert!(TakenTool::from_reply(response(json!({"person_id":"made-up"}))).is_err());

        for (key, value) in [("current", json!(false)), ("tool_group", json!("a.general.proxy")),
            ("session_id", json!("old-main-window")), ("human_core", json!(true))]
        {
            let mut reply = response(Value::Null);
            reply[key] = value;
            assert!(TakenTool::from_reply(reply).is_err(), "{key}");
        }
        let mut reply = response(Value::Null);
        reply.as_object_mut().unwrap().remove("registered_owner");
        assert!(TakenTool::from_reply(reply).is_err());
        for value in [json!("human_core"), json!("beichen_core"), Value::Null] {
            let mut reply = response(Value::Null);
            reply["command"]["approval"] = value;
            assert!(TakenTool::from_reply(reply).is_err());
        }

        assert!(is_live_reply(json!({"current":true})));
        assert!(!is_live_reply(json!({"current":true, "registered_owner":null})));
        assert!(!is_live_reply(json!({"current":false})));
    }
}
