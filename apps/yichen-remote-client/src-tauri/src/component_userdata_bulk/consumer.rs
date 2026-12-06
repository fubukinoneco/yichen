use std::sync::{Arc, Weak};

use serde::Serialize;
use sha2::{Digest, Sha256};
use yichen_contracts::TransferActor;
use yichen_interconnect::client::ClientError;

use crate::component_projection::PortLease;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UserDataBulkKind {
    Read,
    List,
    AtomicReplace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct CallBinding {
    pub(super) port_id: String,
    pub(super) source_id: String,
    pub(super) source_revision: String,
    pub(super) identity_epoch: String,
    pub(super) remote_session_id: String,
    pub(super) client_session_nonce: String,
    pub(super) actor: TransferActor,
    pub(super) component_id: String,
    pub(super) originating_instance_id: String,
    pub(super) request_id: String,
    pub(super) operation_id: String,
    pub(super) relative_path: String,
    pub(super) kind: UserDataBulkKind,
}

/// A weak display reference plus captured native facts. The accepted original
/// operation, not this value, retains the port and its execution lifetime.
#[derive(Clone)]
pub(crate) struct CapturedUserDataCall {
    port: Weak<PortLease>,
    pub(super) binding: CallBinding,
}

impl CapturedUserDataCall {
    pub(crate) fn operation_id(&self) -> &str { &self.binding.operation_id }
    pub(crate) fn component_id(&self) -> &str { &self.binding.component_id }
    pub(crate) fn instance_id(&self) -> &str { &self.binding.originating_instance_id }
    pub(crate) fn client_session_id(&self) -> &str { &self.binding.client_session_nonce }
    pub(crate) fn relative_path(&self) -> &str { &self.binding.relative_path }
    pub(crate) fn kind(&self) -> UserDataBulkKind { self.binding.kind }

    /// Local receiver purpose for this original native operation. Actual
    /// source/size/hash are unknown here and freeze only at authenticated Bound.
    pub(crate) fn receiver_result_id(&self) -> Result<String, ClientError> {
        let facts = (
            &self.binding.source_id,
            &self.binding.actor,
            &self.binding.operation_id,
            &self.binding.component_id,
            &self.binding.originating_instance_id,
            &self.binding.relative_path,
            self.binding.kind,
        );
        let bytes = serde_json::to_vec(&("yichen.component.user-data.receiver-purpose.v1", facts))
            .map_err(|_| "component.user_data_binding_invalid")?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    #[cfg(test)]
    pub(super) fn synthetic(binding: CallBinding) -> Self {
        Self {
            port: Weak::new(),
            binding,
        }
    }

    pub(crate) fn capture(
        port: &Arc<PortLease>,
        request_id: &str,
        operation_id: &str,
        relative_path: &str,
        kind: UserDataBulkKind,
        actor: &TransferActor,
    ) -> Result<Self, ClientError> {
        if !port.is_current() {
            return Err("remote.request_context_changed".into());
        }
        let (_, scope, session) = port.native_file_context();
        actor
            .validate()
            .map_err(|_| "component.user_data_binding_invalid")?;
        if !matches!(actor, TransferActor::ServerMember { member_id, device_id }
            if session.member_id.as_ref() == Some(member_id) && device_id == &session.device_id)
            || request_id.is_empty()
            || request_id.len() > 96
            || !request_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            || !lower_hex(operation_id, 32)
        {
            return Err("component.user_data_binding_invalid".into());
        }
        let package = yichen_standard_tools::component_user_data_package();
        let tool = package
            .tools
            .iter()
            .find(|tool| match kind {
                UserDataBulkKind::Read => {
                    tool.tool_id == yichen_standard_tools::COMPONENT_USER_DATA_READ_TOOL_ID
                }
                UserDataBulkKind::List => {
                    tool.tool_id == yichen_standard_tools::COMPONENT_USER_DATA_LIST_TOOL_ID
                }
                UserDataBulkKind::AtomicReplace => {
                    tool.tool_id
                        == yichen_standard_tools::COMPONENT_USER_DATA_ATOMIC_REPLACE_TOOL_ID
                }
            })
            .ok_or("component.tool_unsupported")?;
        if !jsonschema::is_valid(
            &tool.input_schema["properties"]["relative_path"],
            &serde_json::json!(relative_path),
        ) {
            return Err("component.port_request_invalid".into());
        }
        Ok(Self {
            port: Arc::downgrade(port),
            binding: CallBinding {
                port_id: port.id.clone(),
                source_id: scope.workspace_id.clone(),
                source_revision: scope.source_revision.clone(),
                identity_epoch: scope.epoch.clone(),
                remote_session_id: session.session_id.clone(),
                client_session_nonce: port.client_session_nonce().to_owned(),
                actor: actor.clone(),
                component_id: port.instance.component_id.clone(),
                originating_instance_id: port.instance.instance_id.clone(),
                request_id: request_id.to_owned(),
                operation_id: operation_id.to_owned(),
                relative_path: relative_path.to_owned(),
                kind,
            },
        })
    }

    pub(crate) fn check_before_dispatch(&self) -> Result<Arc<PortLease>, ClientError> {
        let port = self
            .port
            .upgrade()
            .ok_or("remote.request_context_changed")?;
        if !port.is_current() {
            return Err("remote.request_context_changed".into());
        }
        self.check_captured(&port)?;
        Ok(port)
    }

    pub(crate) fn check_after_dispatch(&self) -> Result<Arc<PortLease>, ClientError> {
        let port = self
            .port
            .upgrade()
            .ok_or("remote.request_context_changed")?;
        self.check_captured(&port)?;
        Ok(port)
    }

    fn check_captured(&self, port: &PortLease) -> Result<(), ClientError> {
        let (_, scope, session) = port.native_file_context();
        if port.id != self.binding.port_id
            || scope.workspace_id != self.binding.source_id
            || scope.source_revision != self.binding.source_revision
            || scope.epoch != self.binding.identity_epoch
            || session.session_id != self.binding.remote_session_id
            || port.client_session_nonce() != self.binding.client_session_nonce
            || port.instance.component_id != self.binding.component_id
            || port.instance.instance_id != self.binding.originating_instance_id
            || !matches!(&self.binding.actor, TransferActor::ServerMember { member_id, device_id }
                if session.member_id.as_ref() == Some(member_id) && device_id == &session.device_id)
        {
            return Err("remote.request_context_changed".into());
        }
        port.check_captured_source()
    }
}

pub(super) fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}
