//! Private finite Workbench scope after the original network-instance guard.
//! No scope can be deserialized from renderer arguments, and this is not a new
//! identity, task owner or authorization token.

use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_components::NetworkComponentInstanceOwner;
use yichen_contracts::StandardTaskProducerBinding;

use crate::auth::AuthenticatedNativeIdentityContext;

pub(crate) const REMOTE_COMPONENT_TASK_PORT_REF: &str = "port:llm-workbench-remote-component-v2";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteComponentTaskOperation {
    Submit,
    Get,
    List,
    Cancel,
    ReportPull,
    ReportAck,
    AdmissionStatus,
}

impl RemoteComponentTaskOperation {
    pub(crate) fn from_tool_id(tool_id: &str) -> Result<Self, &'static str> {
        match tool_id {
            "yichen.workbench.task_submit" => Ok(Self::Submit),
            "yichen.workbench.task_get" => Ok(Self::Get),
            "yichen.workbench.task_list" => Ok(Self::List),
            "yichen.workbench.task_cancel" => Ok(Self::Cancel),
            "yichen.workbench.task_terminal_report_pull" => Ok(Self::ReportPull),
            "yichen.workbench.task_terminal_report_ack" => Ok(Self::ReportAck),
            _ => Err("component.remote_task_unsupported"),
        }
    }

    pub(crate) fn feature_slice(self) -> &'static str {
        match self {
            Self::Submit => "llm.task.submit",
            Self::Get | Self::AdmissionStatus => "llm.task.get",
            Self::List => "llm.task.list",
            Self::Cancel => "llm.task.cancel",
            Self::ReportPull => "llm.task.terminal_report.pull",
            Self::ReportAck => "llm.task.terminal_report.ack",
        }
    }

    pub(crate) fn sidecar_operation(self) -> &'static str {
        match self {
            Self::Submit => "remote-component.llm_workbench.task.submit",
            Self::Get => "remote-component.llm_workbench.task.get",
            Self::List => "remote-component.llm_workbench.task.list",
            Self::Cancel => "remote-component.llm_workbench.task.cancel",
            Self::ReportPull => "remote-component.llm_workbench.task.terminal-report.pull",
            Self::ReportAck => "remote-component.llm_workbench.task.terminal-report.ack",
            Self::AdmissionStatus => "remote-component.llm_workbench.task.admission-status",
        }
    }

    pub(crate) fn standard_operation(self) -> &'static str {
        match self {
            Self::Submit => "llm.task.submit",
            Self::Get => "llm.task.get",
            Self::List => "llm.task.list",
            Self::Cancel => "llm.task.cancel",
            Self::ReportPull => "llm.task.terminal-report.pull",
            Self::ReportAck => "llm.task.terminal-report.ack",
            Self::AdmissionStatus => "llm.task.admission-status",
        }
    }

    pub(crate) fn is_readonly(self) -> bool {
        matches!(
            self,
            Self::Get | Self::List | Self::ReportPull | Self::AdmissionStatus
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreparedRemoteComponentTaskScope {
    host_owner_person_id: String,
    native_principal_id: String,
    host_workspace_id: String,
    member_workspace_id: String,
    member_id: String,
    component_id: String,
    instance_id: String,
    producer_binding: StandardTaskProducerBinding,
}

impl PreparedRemoteComponentTaskScope {
    /// Called only after member use, exact current network instance and declared
    /// slice checks. The producer is selected from the installed native catalog.
    pub(crate) fn prepare(
        native: &AuthenticatedNativeIdentityContext,
        owner: &NetworkComponentInstanceOwner,
        instance_id: &str,
        producer: StandardTaskProducerBinding,
    ) -> Result<Self, &'static str> {
        owner
            .validate()
            .map_err(|_| "component.remote_task_scope_denied")?;
        let member_id = owner
            .member_id
            .as_ref()
            .ok_or("component.remote_task_scope_denied")?;
        producer
            .validate()
            .map_err(|_| "component.task_binding_invalid")?;
        if native.owner_person_id.is_empty()
            || native.owner_person_id.len() > 256
            || native.owner_person_id.chars().any(char::is_control)
            || !valid_reference(&owner.workspace_id)
            || producer.principal_id != native.native_principal_id
            || producer.workspace_id != native.personal_workspace_id
            || producer.source_id != native.personal_workspace_id
            || producer.component_id != owner.component_id
            || producer.instance_id != instance_id
            || producer.owner_adapter != "workbench.component.v2"
        {
            return Err("component.remote_task_scope_denied");
        }
        Ok(Self {
            host_owner_person_id: native.owner_person_id.clone(),
            native_principal_id: native.native_principal_id.clone(),
            host_workspace_id: native.personal_workspace_id.clone(),
            member_workspace_id: owner.workspace_id.clone(),
            member_id: member_id.clone(),
            component_id: owner.component_id.clone(),
            instance_id: instance_id.to_owned(),
            producer_binding: producer,
        })
    }

    pub(crate) fn host_owner_person_id(&self) -> &str {
        &self.host_owner_person_id
    }

    pub(crate) fn matches_native(&self, native: &AuthenticatedNativeIdentityContext) -> bool {
        self.host_owner_person_id == native.owner_person_id
            && self.native_principal_id == native.native_principal_id
            && self.host_workspace_id == native.personal_workspace_id
    }

    pub(crate) fn producer_binding(&self) -> &StandardTaskProducerBinding {
        &self.producer_binding
    }

    pub(crate) fn asset_owner_scope(
        &self,
    ) -> Result<crate::workbench_gateway::AuthorizedWorkbenchCallerScope, &'static str> {
        asset_owner_scope(
            &self.host_workspace_id,
            &self.member_workspace_id,
            &self.member_id,
            &self.component_id,
            &self.instance_id,
        )
    }

    pub(crate) fn caller_wire(&self) -> Value {
        serde_json::json!({
            "scope_kind": "remote_component_member.v1",
            "person_id": self.host_owner_person_id,
            "native_principal_id": self.native_principal_id,
            "workspace_id": self.host_workspace_id,
            "member_workspace_id": self.member_workspace_id,
            "member_id": self.member_id,
            "component_id": self.component_id,
            "instance_id": self.instance_id,
            "producer_binding": self.producer_binding,
        })
    }
}

/// File preparation precedes task registration. Both paths use this one
/// original input ownership namespace, never a visitor masquerading as Host.
pub(crate) fn remote_component_asset_owner_scope(
    call: &crate::remote_component_instances::PreparedRemoteComponentStandardToolCall<'_>,
) -> Result<crate::workbench_gateway::AuthorizedWorkbenchCallerScope, &'static str> {
    call.owner()
        .validate()
        .map_err(|_| "component.remote_task_scope_denied")?;
    let member_id = call
        .owner()
        .member_id
        .as_deref()
        .ok_or("component.remote_task_scope_denied")?;
    asset_owner_scope(
        &call.host().native.personal_workspace_id,
        &call.owner().workspace_id,
        member_id,
        &call.owner().component_id,
        &call.instance().instance_id,
    )
}

/// A sealed accepted-transfer proof retains the original input namespace,
/// without restoring the originating instance or granting a new task call.
pub(crate) fn remote_component_continuation_asset_owner_scope(
    continuation: &crate::remote_component_instances::PreparedRemoteComponentAssetContinuation<'_>,
) -> Result<crate::workbench_gateway::AuthorizedWorkbenchCallerScope, &'static str> {
    let owner = continuation.owner();
    owner
        .validate()
        .map_err(|_| "component.remote_task_scope_denied")?;
    let member_id = owner
        .member_id
        .as_deref()
        .ok_or("component.remote_task_scope_denied")?;
    asset_owner_scope(
        &continuation.host().native.personal_workspace_id,
        &owner.workspace_id,
        member_id,
        &owner.component_id,
        continuation.originating_instance_id(),
    )
}

fn asset_owner_scope(
    host_source: &str,
    member_workspace: &str,
    member_id: &str,
    component_id: &str,
    instance_id: &str,
) -> Result<crate::workbench_gateway::AuthorizedWorkbenchCallerScope, &'static str> {
    let bytes = serde_json::to_vec(&(
        "remote-component-task-input.v1",
        host_source,
        member_workspace,
        member_id,
    ))
    .map_err(|_| "component.remote_task_scope_denied")?;
    // The input actor is also a directory segment on Windows.
    let namespace = format!("remote-member-input-{}", hex::encode(Sha256::digest(bytes)));
    crate::workbench_gateway::AuthorizedWorkbenchCallerScope::component(
        &namespace,
        component_id,
        instance_id,
    )
}

fn valid_reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:@/-".contains(&byte))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use yichen_contracts::ComponentCatalogBinding;

    pub(crate) fn fixture() -> (
        AuthenticatedNativeIdentityContext,
        NetworkComponentInstanceOwner,
        StandardTaskProducerBinding,
    ) {
        let native = AuthenticatedNativeIdentityContext {
            owner_person_id: "host-person".into(),
            native_principal_id: "host-principal".into(),
            device_id: "host-device".into(),
            account_name: "Host".into(),
            display_name: "Host".into(),
            personal_workspace_id: "host-workspace".into(),
        };
        let owner = NetworkComponentInstanceOwner {
            workspace_id: "published-workspace".into(),
            person_id: "visitor-person".into(),
            device_id: "visitor-device".into(),
            member_id: Some("a".repeat(32)),
            client_session_id: "current-session".into(),
            component_id: "yichen.entry_wordbook".into(),
        };
        let producer = StandardTaskProducerBinding {
            schema_version: 1,
            provider_id: owner.component_id.clone(),
            type_id: "yichen.entry_wordbook.answer".into(),
            type_version: 1,
            owner_adapter: "workbench.component.v2".into(),
            principal_id: native.native_principal_id.clone(),
            workspace_id: native.personal_workspace_id.clone(),
            source_id: native.personal_workspace_id.clone(),
            component_id: owner.component_id.clone(),
            component_version: "0.2.0".into(),
            instance_id: "current-instance".into(),
            catalog: ComponentCatalogBinding {
                generation: 1,
                catalog_hash: "b".repeat(64),
            },
        };
        (native, owner, producer)
    }

    #[test]
    fn remote_task_scope_keeps_host_owner_and_uses_only_captured_member_provenance() {
        let (native, owner, producer) = fixture();
        let scope = PreparedRemoteComponentTaskScope::prepare(
            &native,
            &owner,
            "current-instance",
            producer,
        )
        .unwrap();
        let wire = scope.caller_wire();
        assert_eq!(wire["person_id"], "host-person");
        assert_eq!(wire["member_id"], "a".repeat(32));
        assert_eq!(wire["member_workspace_id"], "published-workspace");
        assert!(wire.get("device_id").is_none() && wire.get("client_session_id").is_none());
        let asset_owner = scope.asset_owner_scope().unwrap();
        assert!(asset_owner.actor_id().starts_with("remote-member-input-"));
        assert_eq!(asset_owner.actor_id().len(), "remote-member-input-".len() + 64);
        assert!(
            asset_owner
                .actor_id()
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
            "input actor must remain one Windows-safe directory segment"
        );
        assert_ne!(asset_owner.actor_id(), native.owner_person_id);
        assert_ne!(asset_owner.actor_id(), owner.member_id.as_deref().unwrap());
        assert_eq!(asset_owner.caller_id(), owner.component_id);
        assert_eq!(asset_owner.instance_scope(), "current-instance");
        let mut other_owner = owner.clone();
        other_owner.member_id = Some("c".repeat(32));
        let other_scope = PreparedRemoteComponentTaskScope::prepare(
            &native,
            &other_owner,
            "current-instance",
            scope.producer_binding().clone(),
        )
        .unwrap();
        assert_ne!(asset_owner, other_scope.asset_owner_scope().unwrap());
        assert!(scope.matches_native(&native));
        let mut changed = native.clone();
        changed.personal_workspace_id = "other-workspace".into();
        assert!(!scope.matches_native(&changed));
    }

    #[test]
    fn remote_task_scope_rejects_personal_device_and_mismatched_original_binding() {
        let (native, mut owner, producer) = fixture();
        owner.member_id = None;
        assert!(
            PreparedRemoteComponentTaskScope::prepare(
                &native,
                &owner,
                "current-instance",
                producer.clone()
            )
            .is_err()
        );
        owner.member_id = Some("a".repeat(32));
        for field in [
            "principal",
            "workspace",
            "source",
            "component",
            "instance",
            "adapter",
        ] {
            let mut wrong = producer.clone();
            match field {
                "principal" => wrong.principal_id = "visitor-person".into(),
                "workspace" => wrong.workspace_id = "published-workspace".into(),
                "source" => wrong.source_id = "other-source".into(),
                "component" => wrong.component_id = "other.component".into(),
                "instance" => wrong.instance_id = "old-instance".into(),
                _ => wrong.owner_adapter = "other.adapter".into(),
            }
            assert!(
                PreparedRemoteComponentTaskScope::prepare(
                    &native,
                    &owner,
                    "current-instance",
                    wrong
                )
                .is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn remote_task_operations_are_closed_and_only_passive_reads_use_observation() {
        for (tool, operation) in [
            ("task_submit", RemoteComponentTaskOperation::Submit),
            ("task_get", RemoteComponentTaskOperation::Get),
            ("task_list", RemoteComponentTaskOperation::List),
            ("task_cancel", RemoteComponentTaskOperation::Cancel),
            (
                "task_terminal_report_pull",
                RemoteComponentTaskOperation::ReportPull,
            ),
            (
                "task_terminal_report_ack",
                RemoteComponentTaskOperation::ReportAck,
            ),
        ] {
            assert_eq!(
                RemoteComponentTaskOperation::from_tool_id(&format!("yichen.workbench.{tool}")),
                Ok(operation)
            );
        }
        for denied in [
            "llm.control.cancel",
            "yichen.workbench.task_admission_status",
            "browser.navigate",
            "screen.capture",
            "invoke",
        ] {
            assert!(RemoteComponentTaskOperation::from_tool_id(denied).is_err());
        }
        assert!(RemoteComponentTaskOperation::AdmissionStatus.is_readonly());
        assert_eq!(
            RemoteComponentTaskOperation::AdmissionStatus.feature_slice(),
            "llm.task.get"
        );
        for operation in [
            RemoteComponentTaskOperation::Submit,
            RemoteComponentTaskOperation::Cancel,
            RemoteComponentTaskOperation::ReportAck,
        ] {
            assert!(!operation.is_readonly());
        }
    }

    #[test]
    fn remote_task_payload_reuses_original_dtos_and_cannot_select_owner_port_or_inputs() {
        use crate::component_llm_workbench::remote_component_task_payload;
        let (native, owner, producer) = fixture();
        let scope = PreparedRemoteComponentTaskScope::prepare(
            &native,
            &owner,
            "current-instance",
            producer,
        )
        .unwrap();
        let args = serde_json::json!({ "caller_idempotency_key": "original-key", "goal": "Answer the question",
            "acceptance_contract": { "summary": "Answer", "criteria": ["Respond"], "forbidden_outcomes": [] } });
        let payload = remote_component_task_payload(
            &scope,
            RemoteComponentTaskOperation::Submit,
            args.clone(),
        )
        .unwrap();
        assert_eq!(payload["task_port_ref"], REMOTE_COMPONENT_TASK_PORT_REF);
        assert_eq!(payload["caller_idempotency_key"], "original-key");
        assert!(payload.get("caller_scope").is_none());
        for field in [
            "person_id",
            "member_id",
            "caller_scope",
            "allowed_tool_refs",
            "task_port_ref",
            "operation",
        ] {
            let mut overridden = args.clone();
            overridden[field] = serde_json::json!("owner-value");
            assert!(
                remote_component_task_payload(
                    &scope,
                    RemoteComponentTaskOperation::Submit,
                    overridden
                )
                .is_err()
            );
        }
        let mut images = args;
        images["asset_bindings"] = serde_json::json!([{ "asset_id": "image", "handle": {
            "handle_id": "owner-picker-image", "kind": "image", "mime_type": "image/png", "display_name": "image.png",
            "size_bytes": 1, "sha256": "c".repeat(64), "expires_at_unix_ms": 1 } }]);
        assert_eq!(
            remote_component_task_payload(&scope, RemoteComponentTaskOperation::Submit, images),
            Err("component.remote_task_assets_unavailable")
        );
        let list = remote_component_task_payload(
            &scope,
            RemoteComponentTaskOperation::List,
            serde_json::json!({}),
        )
        .unwrap();
        assert_eq!(list["limit"], 25);
        let status = remote_component_task_payload(
            &scope,
            RemoteComponentTaskOperation::AdmissionStatus,
            serde_json::json!({ "caller_idempotency_key": "original-key" }),
        )
        .unwrap();
        assert_eq!(status["operation"], "llm.task.admission-status");
        assert_eq!(status["task_port_ref"], REMOTE_COMPONENT_TASK_PORT_REF);
    }
}
