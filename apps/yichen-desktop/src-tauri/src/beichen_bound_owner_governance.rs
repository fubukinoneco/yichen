use std::sync::Mutex;

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use yichen_contracts::SidecarHostRequest;
use yichen_xingshi_runtime::{
    BEICHEN_NATIVE_STABLE_ENDPOINT, GovernanceAuthorizationDecision, HardPermission,
    RuntimeIdentityResolution, RuntimeIdentityResolveRequest, YICHEN_NATIVE_INGRESS_DOMAIN,
};

use super::{XingshiCognitionReaderBinding, governance_reader_binding, map_governance_storage_error};
use crate::auth::{AuthenticatedNativeIdentityContext, DesktopIdentityState};
use crate::mode::DesktopModeState;

pub(super) const OPERATION: &str = "beichen.connector_ingress_host.governance_authorize_bound_owner";
pub(super) const UNAVAILABLE: &str = "beichen.governance.context_scope_unavailable";
const MISMATCH: &str = "beichen.governance.context_scope_mismatch";
const INVALID: &str = "beichen.governance.invalid_request";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExpectedBinding {
    owner_id: String,
    workspace_id: String,
    native_principal_id: String,
    person_id: String,
    permission_group_id: String,
    minimum_governance_revision: u64,
    permission: HardPermission,
}

impl ExpectedBinding {
    fn parse(parent: &str, request: &SidecarHostRequest) -> Result<Self, &'static str> {
        if request.parent_request_id != parent || request.operation != OPERATION {
            return Err(MISMATCH);
        }
        Self::from_payload(request.payload.clone())
    }

    pub(super) fn from_payload(payload: Value) -> Result<Self, &'static str> {
        let value: Self = serde_json::from_value(payload).map_err(|_| INVALID)?;
        if value.minimum_governance_revision == 0 || value.permission != HardPermission::WorkspaceWrite
            || [&value.owner_id, &value.workspace_id, &value.native_principal_id, &value.person_id,
                &value.permission_group_id].into_iter().any(|id| id.is_empty() || id.len() > 256 || id.chars().any(char::is_control))
        {
            return Err(INVALID);
        }
        Ok(value)
    }

    fn matches_native(&self, installed_person: &str, native: &AuthenticatedNativeIdentityContext) -> bool {
        native.owner_person_id == installed_person && native.owner_person_id == self.owner_id
            && native.personal_workspace_id == self.workspace_id && native.native_principal_id == self.native_principal_id
    }

    fn matches_person(&self, resolved: &RuntimeIdentityResolution) -> bool {
        resolved.person_id == self.person_id && resolved.permission_group_id == self.permission_group_id
    }
}

fn current_projection(
    expected: &ExpectedBinding,
    mut resolve: impl FnMut() -> Result<Option<RuntimeIdentityResolution>, &'static str>,
    authorize: impl FnOnce(&str, HardPermission) -> Result<GovernanceAuthorizationDecision, &'static str>,
) -> Result<Value, &'static str> {
    let resolved = resolve()?.filter(|resolved| expected.matches_person(resolved)).ok_or(MISMATCH)?;
    let decision = authorize(&resolved.person_id, expected.permission)?;
    if decision.group_id != resolved.permission_group_id
        || decision.governance_revision < expected.minimum_governance_revision
    {
        return Err(MISMATCH);
    }
    // Identity and governance have separate read APIs. Reject a decision if
    // the native account binding moved between their observations.
    if !resolve()?.is_some_and(|observed| expected.matches_person(&observed)
        && observed.record_id == resolved.record_id && observed.revision == resolved.revision
        && observed.account_key == resolved.account_key)
    {
        return Err(MISMATCH);
    }
    Ok(json!({"allowed": decision.allowed, "person_id": resolved.person_id,
        "permission": expected.permission.as_contract_str(), "permission_group_id": decision.group_id,
        "group_revision": decision.group_revision, "governance_revision": decision.governance_revision}))
}

pub(super) fn read_current(expected: &ExpectedBinding, cognition_reader: &Mutex<Option<XingshiCognitionReaderBinding>>,
    installed_person: &str, native: &AuthenticatedNativeIdentityContext,
) -> Result<Value, &'static str> {
    if !expected.matches_native(installed_person, native) { return Err(MISMATCH); }
    let (reader, governance, workspace_id, _operation) = governance_reader_binding(cognition_reader,
        &native.owner_person_id, Some(&native.personal_workspace_id))?;
    let lookup = RuntimeIdentityResolveRequest { workspace_id,
        ingress_domain: YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
        stable_endpoint: BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
        channel_account_id: native.native_principal_id.clone(),
    };
    current_projection(expected,
        || reader.try_resolve_runtime_identity(&lookup).map_err(map_governance_storage_error),
        |person_id, permission| governance.authorize_person_effect(&lookup.workspace_id, person_id, permission)
            .map_err(map_governance_storage_error))
}

pub(super) fn read(app: &AppHandle, cognition_reader: &Mutex<Option<XingshiCognitionReaderBinding>>,
    installed_person: &str, parent: &str, request: &SidecarHostRequest, worker_current: impl Fn() -> bool,
) -> Result<Value, &'static str> {
    let expected = ExpectedBinding::parse(parent, request)?;
    let identity = app.try_state::<DesktopIdentityState>().ok_or(UNAVAILABLE)?;
    let mode = app.try_state::<DesktopModeState>().ok_or(UNAVAILABLE)?;
    let host_current = || worker_current() && crate::ensure_personal_beichen_available(&mode).is_ok();
    if !host_current() { return Err(UNAVAILABLE); }
    let native = identity.try_authenticated_interconnect_scope()?.ok_or(UNAVAILABLE)?;
    let result = read_current(&expected, cognition_reader, installed_person, &native.native)?;
    let live = identity.try_authenticated_interconnect_scope()?.ok_or(UNAVAILABLE)?;
    if !host_current() || live.epoch != native.epoch || live.native != native.native || live.profile != native.profile
        || live.identity_public_key != native.identity_public_key || live.device_public_key != native.device_public_key
    {
        return Err(MISMATCH);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARENT: &str = "managed-service-parent";

    fn packet() -> SidecarHostRequest {
        SidecarHostRequest { protocol_version: yichen_contracts::SIDECAR_PROTOCOL_VERSION,
            parent_request_id: PARENT.to_owned(), gateway_request_id: "bound-owner-fixture".to_owned(),
            operation: OPERATION.to_owned(), payload: json!({"owner_id":"owner", "workspace_id":"workspace",
                "native_principal_id":"device-principal", "person_id":"PID_A", "permission_group_id":"PGR_A",
                "minimum_governance_revision":7, "permission":"workspace.write"}),
        }
    }

    #[test]
    fn bound_owner_governance_accepts_only_the_installed_service_and_fixed_permission() {
        let request = packet();
        yichen_contracts::SidecarOutboundFrame::HostRequest(request.clone()).validate().unwrap();
        let expected = ExpectedBinding::parse(PARENT, &request).unwrap();
        assert!(ExpectedBinding::parse("old-foreground-request", &request).is_err());
        let mut unrelated = packet();
        unrelated.operation = "beichen.workbench.control".to_owned();
        assert!(ExpectedBinding::parse(PARENT, &unrelated).is_err());
        for (key, value) in [("allowed", json!(true)), ("human_core", json!(true)),
            ("permission", json!("automation.manage")), ("minimum_governance_revision", json!(0))]
        {
            let mut altered = packet();
            altered.payload[key] = value;
            assert!(ExpectedBinding::parse(PARENT, &altered).is_err(), "{key}");
        }

        let mut native = AuthenticatedNativeIdentityContext { owner_person_id: "owner".to_owned(),
            native_principal_id: "device-principal".to_owned(), personal_workspace_id: "workspace".to_owned(),
            device_id: "device".to_owned(), account_name: "account".to_owned(), display_name: "Owner".to_owned(),
        };
        assert!(expected.matches_native("owner", &native));
        assert!(!expected.matches_native("different-runtime-owner", &native));
        native.personal_workspace_id = "copied-personal-workspace".to_owned();
        assert!(!expected.matches_native("owner", &native));
        native.personal_workspace_id = "workspace".to_owned();
        native.native_principal_id = "another-device".to_owned();
        assert!(!expected.matches_native("owner", &native));
    }

    #[test]
    fn bound_owner_governance_reports_live_revocation_and_rejects_rebinding_or_rollback() {
        let expected = ExpectedBinding::parse(PARENT, &packet()).unwrap();
        let resolved = RuntimeIdentityResolution { account_key: "native-key".to_owned(), record_id: "current-link".to_owned(),
            person_id: "PID_A".to_owned(), permission_group_id: "PGR_A".to_owned(), revision: 3, person_profile: None,
        };
        let mut decision = GovernanceAuthorizationDecision { allowed: true, group_id: "PGR_A".to_owned(),
            group_revision: 2, governance_revision: 8 };
        let view = |decision: &GovernanceAuthorizationDecision| current_projection(&expected, || Ok(Some(resolved.clone())),
            |person, permission| {
                assert_eq!(person, "PID_A");
                assert_eq!(permission, HardPermission::WorkspaceWrite);
                Ok(decision.clone())
            });
        assert_eq!(view(&decision).unwrap(), json!({"allowed": true, "person_id":"PID_A", "permission":"workspace.write",
            "permission_group_id":"PGR_A", "group_revision":2, "governance_revision":8}));
        decision.allowed = false;
        decision.governance_revision = 9;
        assert_eq!(view(&decision).unwrap()["allowed"], false);
        decision.governance_revision = 6;
        assert_eq!(view(&decision), Err(MISMATCH));

        let mut other = resolved.clone();
        other.person_id = "PID_B".to_owned();
        assert_eq!(current_projection(&expected, || Ok(Some(other.clone())), |_, _| panic!("not this person")), Err(MISMATCH));
        decision.governance_revision = 9;
        decision.allowed = true;
        let mut reads = [resolved, other].into_iter();
        assert_eq!(current_projection(&expected, || Ok(reads.next()), |_, _| Ok(decision)), Err(MISMATCH));
    }
}
