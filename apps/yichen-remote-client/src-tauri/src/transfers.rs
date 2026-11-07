use yichen_contracts::{RemoteAuthenticatedSession, RemoteRequestEffect, RemoteWireRequest, RemoteWireResponse,
    TransferDirection, TransferManagementRequest as Action, TransferManagementResponse as Response,
    WorkspaceTransferCancelDownloadRequest, WorkspaceTransferQueuePage, WorkspaceTransferQueueRequest,
    WorkspaceTransferTaskRequest, WorkspaceTransferTaskView};
use yichen_interconnect::client::*;

use crate::{FeedbackStage, RemoteClient, SourceSelection, state::Scope};

pub(crate) struct VerifiedTransferResponse {
    pub(crate) response: Response,
    pub(crate) control_peer: std::net::SocketAddr,
    pub(crate) pinned: yichen_interconnect::PinnedServerCertificate,
}

impl RemoteClient {
    pub fn transfer_queue(&self, selection: &SourceSelection, request: WorkspaceTransferQueueRequest)
        -> Result<WorkspaceTransferQueuePage, ClientError> {
        request.validate().map_err(|_| "transfer.invalid_request")?;
        check_workspace(selection, &request.workspace_id)?;
        let _work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        let action = Action::Queue { after_sequence: request.after_sequence, limit: request.limit };
        let (response, _) = self.transfer_read(&scope, &action)?;
        let Response::Queue { tasks, next_sequence } = response else { return Err("remote.response_binding_invalid".into()); };
        Ok(WorkspaceTransferQueuePage { workspace_id: scope.workspace_id, tasks, next_sequence })
    }

    pub fn transfer_query(&self, selection: &SourceSelection, request: WorkspaceTransferTaskRequest)
        -> Result<WorkspaceTransferTaskView, ClientError> {
        request.validate().map_err(|_| "transfer.invalid_request")?;
        check_workspace(selection, &request.workspace_id)?;
        let _work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        let (response, _) = self.transfer_read(&scope, &Action::Query { identity: request.identity })?;
        Ok(transfer_task_view(&scope.workspace_id, response)?)
    }

    pub fn transfer_cancel_download(&self, selection: &SourceSelection, request: WorkspaceTransferCancelDownloadRequest)
        -> Result<WorkspaceTransferTaskView, ClientError> {
        request.validate().map_err(|_| "transfer.invalid_request")?;
        check_workspace(selection, &request.workspace_id)?;
        let _work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        let (response, session) = self.transfer_read(&scope, &Action::Query { identity: request.identity.clone() })?;
        let current = transfer_task_view(&scope.workspace_id, response)?;
        validate_cancel_download(&current, &request)?;
        // The query's actual session is retained. A concurrent account switch
        // cannot move this cancellation to a newly authenticated principal.
        let action = Action::Cancel { identity: request.identity, expected_revision: request.expected_revision };
        let response = self.send_transfer(&scope, &session, &action)?;
        verified_mutation_result(transfer_task_view(&scope.workspace_id, response).map_err(ClientError::from))
    }

    fn transfer_read(&self, scope: &Scope, action: &Action) -> Result<(Response, RemoteAuthenticatedSession), ClientError> {
        if transfer_effect_and_key(action).0 != RemoteRequestEffect::ReadOnly { return Err("transfer.invalid_request".into()); }
        read_with_reauthentication(|| self.authenticated_session(scope, None),
            |session| self.send_transfer(scope, session, action).map(|response| (response, session.clone())),
            |session| { self.check(scope)?; if self.core.sessions.invalidate_if_current(session)? {
                self.core.pool.invalidate_source(&scope.workspace_id);
            } Ok(()) })
    }

    pub(crate) fn check_transfer_session(&self, scope: &Scope, session: &RemoteAuthenticatedSession) -> Result<(), &'static str> {
        let record = {
            let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
            Self::check_locked(&inner, scope)?;
            inner.sources.get(&scope.workspace_id).ok_or("remote.request_context_changed")?.record.clone()
        };
        let binding = self.binding(scope);
        if !session_matches_member_card(&scope.workspace_id, record.member_card.as_ref(), session) {
            return Err("remote.request_context_changed");
        }
        let current = self.core.sessions.cached(binding.workspace_id, binding.person_id, binding.device_id,
            &record.license.claims.tls_certificate_sha256, unix_time_ms()?)?;
        if current.as_ref().is_none_or(|current| current.session_id != session.session_id
            || current.member_id != session.member_id || current.policy_generation != session.policy_generation) {
            return Err("remote.request_context_changed");
        }
        self.check(scope)
    }

    fn send_transfer(&self, scope: &Scope, session: &RemoteAuthenticatedSession, action: &Action)
        -> Result<Response, ClientError> {
        self.send_transfer_captured(scope, session, action, None).map(|response| response.response)
    }

    pub(crate) fn send_transfer_until(&self, scope: &Scope, session: &RemoteAuthenticatedSession,
        action: &Action, deadline: std::time::Instant) -> Result<VerifiedTransferResponse, ClientError> {
        self.send_transfer_captured(scope, session, action, Some(deadline))
    }

    fn send_transfer_captured(&self, scope: &Scope, session: &RemoteAuthenticatedSession, action: &Action,
        deadline: Option<std::time::Instant>) -> Result<VerifiedTransferResponse, ClientError> {
        self.send_transfer_captured_observed(scope, session, action, deadline, &mut |_| {})
    }

    pub(crate) fn send_transfer_until_observed(&self, scope: &Scope, session: &RemoteAuthenticatedSession,
        action: &Action, deadline: std::time::Instant,
        interrupted: &mut dyn FnMut(yichen_interconnect::binary_data::BinaryRangeTransportEvent)) -> Result<VerifiedTransferResponse, ClientError> {
        self.send_transfer_captured_observed(scope, session, action, Some(deadline), interrupted)
    }

    fn send_transfer_captured_observed(&self, scope: &Scope, session: &RemoteAuthenticatedSession, action: &Action,
        deadline: Option<std::time::Instant>,
        interrupted: &mut dyn FnMut(yichen_interconnect::binary_data::BinaryRangeTransportEvent)) -> Result<VerifiedTransferResponse, ClientError> {
        let started = std::time::Instant::now();
        let effect = transfer_effect_and_key(action).0;
        let result = (|| {
            crate::authentication::check_network_deadline(deadline)?;
            let request = transfer_request(&scope.workspace_id, &session.session_id, action, unix_time_ms()?)?;
            let (mut connection, pinned) = self.checkout_with_pin_until(scope, session, deadline)?;
            self.check_transfer_session(scope, session)?;
            let sent = exchange_raw_observed(&mut connection, &RemoteWireRequest::Session { request: Box::new(request.clone()) },
                &random_hex::<16>()?, &mut |event| {
                    interrupted(event);
                    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                    self.observe_receiver_workspace_transport_failure(scope, Some(session), event);
                })
                .map_err(|code| {
                    #[cfg(feature = "owned-consumer-fixture")]
                    consumer_diagnostics::exchange_failure(action, code);
                    ClientError::from(code)
                }).and_then(|response| {
                    if let RemoteWireResponse::Failure { error } = &response {
                        let trace_matches = error.trace_id == request.trace.trace_id;
                        #[cfg(feature = "owned-consumer-fixture")]
                        consumer_diagnostics::failure_wire(action, &error.code, trace_matches);
                        if !trace_matches {
                            return Err("remote.response_binding_invalid".into());
                        }
                    }
                    #[cfg(feature = "owned-consumer-fixture")]
                    let wire_binding = consumer_diagnostics::wire_binding(&request, &response);
                    let data = session_response(&request, response).map_err(|error| {
                        #[cfg(feature = "owned-consumer-fixture")]
                        consumer_diagnostics::session_failure(action, &wire_binding, error.code());
                        error
                    })?;
                    let local_device_id = scope.material.device.license().device_id().as_str();
                    let now = unix_time_ms()?;
                    #[cfg(feature = "owned-consumer-fixture")]
                    let diagnostic_data = data.clone();
                    Ok(decode_transfer_response(data, action, session, local_device_id, now).map_err(|code| {
                        #[cfg(feature = "owned-consumer-fixture")]
                        consumer_diagnostics::decode_failure(&diagnostic_data, action, session, local_device_id, now, code);
                        code
                    })?)
                });
            let response = if effect == RemoteRequestEffect::Mutation { verified_mutation_result(sent)? } else { sent? };
            let published = self.check_transfer_session(scope, session)
                .and_then(|_| self.publish_capability_success(scope, session))
                .and_then(|_| crate::authentication::check_network_deadline(deadline)).map_err(ClientError::from);
            if effect == RemoteRequestEffect::Mutation { verified_mutation_result(published)?; } else { published?; }
            let control_peer = connection.peer_addr();
            connection.finish_success();
            Ok(VerifiedTransferResponse { response, control_peer, pinned })
        })();
        self.core.diagnostics.record(FeedbackStage::Transfer, result.as_ref().map(|_| ()).map_err(|error: &ClientError| error.code()),
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        result
    }
}

fn check_workspace(selection: &SourceSelection, workspace_id: &str) -> Result<(), &'static str> {
    if selection.workspace_id != workspace_id { Err("remote.request_context_changed") } else { Ok(()) }
}

fn validate_cancel_download(view: &WorkspaceTransferTaskView, request: &WorkspaceTransferCancelDownloadRequest)
    -> Result<(), &'static str> {
    if view.workspace_id != request.workspace_id || view.task.identity != request.identity { return Err("remote.response_binding_invalid"); }
    if view.task.direction != TransferDirection::Download || !view.task.can_cancel { return Err("transfer.denied"); }
    if view.task.revision != request.expected_revision { return Err("transfer.conflict"); }
    Ok(())
}

fn verified_mutation_result<T>(result: Result<T, ClientError>) -> Result<T, ClientError> {
    result.map_err(|error| match &error {
        ClientError::Remote(failure) if failure.validate().is_ok() && matches!(failure.code.as_str(),
            "transfer.denied" | "transfer.revoked" | "transfer.expired" | "transfer.invalid_state" | "transfer.conflict"
            | "transfer.invalid_request" | "transfer.integrity" | "transfer.limited" | "transfer.effect_uncertain"
            | "transfer.source_unavailable" | "transfer.storage_unavailable" | "remote.session_expired"
            | "remote.session_required" | "remote.capability_forbidden" | "server.account_login_required" | "server.membership_required") => error,
        _ => "remote.mutation_effect_uncertain".into(),
    })
}

#[cfg(test)]
mod tests;

#[cfg(feature = "owned-consumer-fixture")]
pub(crate) mod consumer_diagnostics;

