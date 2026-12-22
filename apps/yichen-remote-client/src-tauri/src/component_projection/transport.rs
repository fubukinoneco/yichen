use std::sync::{Mutex, TryLockError};
use std::time::Instant;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use yichen_contracts::{
    ComponentServiceMode, RemoteAuthenticatedSession, RemoteRequestEffect, RemoteWireRequest,
    WorkspacePageAvailability, WorkspaceRemoteCapabilityInvokeRequest,
};
use yichen_interconnect::client::{
    ClientError, capability_request, capability_result, exchange, random_hex,
    session_matches_member_card, unix_time_ms,
};

use crate::{ConnectionStatus, RemoteClient, state::Scope};

pub(super) fn create_was_refused(error: &ClientError) -> bool {
    // Only correlated replies from the original pinned Host, and only errors
    // which that Host returns before allocating this Create's instance.
    matches!(error, ClientError::Remote(error) if matches!(error.code.as_str(),
        "remote.capability_forbidden" | "remote.capability_arguments_invalid"
        | "server.authorization_denied" | "component.catalog_stale"
        | "remote.component_instance_capacity_reached"))
}

pub(super) struct Route {
    pub client: RemoteClient,
    pub scope: Scope,
    pub session: RemoteAuthenticatedSession,
    pub component_id: String,
    pub version: String,
    pub nonce: String,
    sequence: Mutex<u64>,
    mutation_gate: Mutex<()>,
}

impl Route {
    pub fn new(
        client: RemoteClient,
        scope: Scope,
        component_id: String,
        version: String,
    ) -> Result<Self, ClientError> {
        let session = client.authenticated_session(&scope, None)?;
        let route = Self {
            client,
            scope,
            session,
            component_id,
            version,
            nonce: random_hex::<16>()?,
            sequence: Mutex::new(0),
            mutation_gate: Mutex::new(()),
        };
        route.check()?;
        Ok(route)
    }

    pub fn check(&self) -> Result<(), ClientError> {
        let inner = self
            .client
            .core
            .inner
            .lock()
            .map_err(|_| "client.state_unavailable")?;
        self.check_inner(&inner, false)
    }

    pub fn try_check(&self) -> Result<(), ClientError> {
        let inner = self
            .client
            .core
            .inner
            .try_lock()
            .map_err(|error| match error {
                TryLockError::WouldBlock => "remote.control_busy",
                TryLockError::Poisoned(_) => "client.state_unavailable",
            })?;
        self.check_inner(&inner, true)
    }

    pub(super) fn check_inner(
        &self,
        inner: &crate::state::Inner,
        nonblocking: bool,
    ) -> Result<(), ClientError> {
        RemoteClient::check_locked(inner, &self.scope)?;
        let source = inner
            .sources
            .get(&self.scope.workspace_id)
            .ok_or("remote.request_context_changed")?;
        if source.status != ConnectionStatus::Connected
            || !source.record.page.as_ref().is_some_and(|page| {
                page.components.iter().any(|slot| {
                    slot.component_id == self.component_id
                        && slot.required_version == self.version
                        && slot.availability == WorkspacePageAvailability::Available
                        && slot.service_mode == Some(ComponentServiceMode::WorkspaceService)
                })
            })
            || !session_matches_member_card(
                &self.scope.workspace_id,
                source.record.member_card.as_ref(),
                &self.session,
            )
        {
            return Err("remote.component_unavailable".into());
        }
        let binding = self.client.binding(&self.scope);
        let sessions = &self.client.core.sessions;
        let current = if nonblocking {
            sessions.try_cached(
                binding.workspace_id,
                binding.person_id,
                binding.device_id,
                &source.record.license.claims.tls_certificate_sha256,
                unix_time_ms()?,
            )
        } else {
            sessions.cached(
                binding.workspace_id,
                binding.person_id,
                binding.device_id,
                &source.record.license.claims.tls_certificate_sha256,
                unix_time_ms()?,
            )
        }?
        .ok_or("remote.request_context_changed")?;
        if current.session_id != self.session.session_id
            || current.member_id != self.session.member_id
            || current.person_id != self.session.person_id
            || current.device_id != self.session.device_id
        {
            return Err("remote.request_context_changed".into());
        }
        Ok(())
    }

    pub fn prepare(
        &self,
        action: &'static str,
        request: Option<Value>,
    ) -> Result<WorkspaceRemoteCapabilityInvokeRequest, ClientError> {
        let mutation = match action {
            "component.catalog"
            | "component.instance_status_get"
            | "component.content_get"
            | "component.instance_command_pull"
            | "component.standard_tool_support"
            | "component.user_data_list"
            | "component.user_data_read"
            | "component.annotation_list"
            | "component.llm_workbench.task.get"
            | "component.llm_workbench.task.list"
            | "component.llm_workbench.task.terminal_report.pull"
            | "component.llm_workbench.task.admission_status" => false,
            "component.instance_create"
            | "component.instance_close"
            | "component.view_activate"
            | "component.instance_status_publish"
            | "component.content_publish"
            | "component.content_patch_reject"
            | "component.instance_command_ack"
            | "component.user_data_atomic_replace"
            | "component.user_data_atomic_replace_reference"
            | "component.user_data_delete"
            | "component.annotation_upsert"
            | "component.annotation_delete"
            | "component.llm_workbench.task.submit"
            | "component.llm_workbench.task.cancel"
            | "component.llm_workbench.task.terminal_report.ack"
            | "component.file_picker.prepare_asset_reference" => true,
            _ => return Err("remote.capability_forbidden".into()),
        };
        self.check()?;
        let mut sequence = if mutation {
            Some(
                self.sequence
                    .try_lock()
                    .map_err(|_| "remote.control_busy")?,
            )
        } else {
            None
        };
        let mut arguments = json!({"client_session_id":self.nonce});
        if let Some(sequence) = sequence.as_mut() {
            **sequence = sequence
                .checked_add(1)
                .filter(|value| *value <= 9_007_199_254_740_991)
                .ok_or("remote.component_sequence_invalid")?;
            arguments["mutation_sequence"] = json!(**sequence);
        }
        if let Some(request) = request {
            arguments["request"] = request;
        }
        let invocation = WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: self.scope.workspace_id.clone(),
            content_id: self.component_id.clone(),
            action: action.into(),
            effect: if mutation {
                RemoteRequestEffect::Mutation
            } else {
                RemoteRequestEffect::ReadOnly
            },
            idempotency_key: if mutation {
                Some(random_hex::<16>()?)
            } else {
                None
            },
            arguments,
        };
        invocation
            .validate()
            .map_err(|_| "component.port_request_invalid")?;
        Ok(invocation)
    }

    // Open/create facts are retained by the existing view slot before this physical send.
    pub fn invoke_prepared<T: DeserializeOwned>(
        &self,
        invocation: &WorkspaceRemoteCapabilityInvokeRequest,
    ) -> Result<T, ClientError> {
        self.invoke_prepared_until(invocation, None, || Ok(()))
    }

    pub(super) fn invoke_prepared_until<T: DeserializeOwned>(
        &self,
        invocation: &WorkspaceRemoteCapabilityInvokeRequest,
        deadline: Option<Instant>,
        before_send: impl FnOnce() -> Result<(), ClientError>,
    ) -> Result<T, ClientError> {
        self.check()?;
        if invocation.workspace_id != self.scope.workspace_id
            || invocation.content_id != self.component_id
            || invocation
                .arguments
                .get("client_session_id")
                .and_then(Value::as_str)
                != Some(self.nonce.as_str())
        {
            return Err("remote.request_context_changed".into());
        }
        let mutation = invocation.effect == RemoteRequestEffect::Mutation;
        // The wire session capability is workspace.read; the Host separately enforces component:<id>:use.
        let envelope =
            capability_request(invocation, &self.session, "workspace.read", unix_time_ms()?)?;
        let mut connection = self.client.checkout_until(&self.scope, &self.session, deadline)?;
        self.check()?;
        before_send()?;
        let result = exchange(
            &mut connection,
            RemoteWireRequest::Session {
                request: Box::new(envelope.clone()),
            },
        )
        .and_then(|response| capability_result(&envelope, invocation, response))
        .and_then(|result| {
            serde_json::from_value(result.data)
                .map_err(|_| "remote.capability_response_invalid".into())
        });
        #[cfg(feature = "owned-consumer-fixture")]
        if matches!(
            invocation.action.as_str(),
            "component.user_data_atomic_replace_reference"
                | "component.file_picker.prepare_asset_reference"
        ) && let Err(error) = &result
        {
            let (class, raw_code) = match error {
                ClientError::Local(code) => ("Local", *code),
                ClientError::Remote(failure) => ("Remote", failure.code.as_str()),
            };
            let code = match raw_code {
                code @ ("remote.capability_arguments_invalid"
                | "remote.capability_effect_mismatch"
                | "remote.capability_forbidden"
                | "remote.capability_response_invalid"
                | "remote.capability_response_binding_invalid"
                | "remote.request_invalid"
                | "remote.request_send_failed"
                | "remote.response_receive_failed"
                | "remote.response_invalid"
                | "remote.response_binding_invalid"
                | "remote.idempotency_binding_invalid"
                | "remote.idempotency_conflict"
                | "remote.idempotency_expired"
                | "remote.idempotency_required"
                | "remote.idempotency_response_invalid"
                | "remote.component_access_denied"
                | "remote.component_operation_pending"
                | "remote.component_sequence_invalid"
                | "remote.component_session_closed"
                | "remote.component_state_unavailable"
                | "remote.component_tool_adapter_unavailable"
                | "remote.mutation_effect_uncertain"
                | "component.standard_tool_scope_denied"
                | "component.user_data_bulk_binding_invalid"
                | "component.user_data_bulk_source_changed"
                | "component.user_data_bulk_source_unavailable"
                | "component.user_data_bulk_integrity_failed"
                | "component.user_data_busy"
                | "component.user_data_state_unavailable"
                | "component.user_data_write_failed"
                | "component.file_asset_scope_mismatch"
                | "component.file_asset_transfer_unavailable"
                | "component.file_asset_transfer_invalid"
                | "component.file_asset_content_unavailable"
                | "llm.workbench.caller_scope_invalid"
                | "llm.workbench.asset_binding_invalid"
                | "llm.workbench.asset_identifier_invalid"
                | "llm.workbench.asset_name_invalid"
                | "llm.workbench.asset_size_invalid"
                | "llm.workbench.asset_time_invalid"
                | "llm.workbench.asset_source_unavailable"
                | "llm.workbench.asset_content_unavailable"
                | "llm.workbench.asset_content_mismatch"
                | "llm.workbench.asset_store_unavailable"
                | "llm.workbench.asset_store_conflict"
                | "llm.workbench.asset_path_invalid"
                | "llm.workbench.asset_path_rejected"
                | "server.authorization_denied"
                | "server.authorization_not_active"
                | "server.authorization_unavailable"
                | "server.authorization_effect_uncertain") => code,
                _ => "other",
            };
            let evidence = if invocation.action == "component.user_data_atomic_replace_reference" {
                "component userdata finalize response evidence"
            } else {
                "component asset finalize response evidence"
            };
            eprintln!("{}: class={} code={}", evidence, class, code);
        }
        let verified_pending = matches!(&result, Err(ClientError::Remote(failure))
            if matches!(failure.code.as_str(), "remote.component_operation_pending" | "remote.operation_pending"));
        let refused_create = invocation.action == "component.instance_create"
            && result.as_ref().err().is_some_and(create_was_refused);
        let result = if mutation && !verified_pending && !refused_create {
            crate::capability::mutation_result(result)
        } else {
            result
        }?;
        connection.finish_success();
        // The caller separately suppresses replies to a retired local port. The sent effect is not undone.
        Ok(result)
    }

    pub fn invoke<T: DeserializeOwned>(
        &self,
        action: &'static str,
        request: Option<Value>,
    ) -> Result<T, ClientError> {
        let _mutation = if matches!(
            action,
            "component.instance_create"
                | "component.instance_close"
                | "component.view_activate"
                | "component.instance_status_publish"
                | "component.content_publish"
                | "component.content_patch_reject"
                | "component.instance_command_ack"
        ) {
            Some(
                self.mutation_gate
                    .try_lock()
                    .map_err(|_| "remote.control_busy")?,
            )
        } else {
            None
        };
        let invocation = self.prepare(action, request)?;
        self.invoke_prepared(&invocation)
    }
}
