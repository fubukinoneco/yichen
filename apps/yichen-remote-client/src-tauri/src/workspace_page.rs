use serde_json::Value;
use yichen_contracts::{REMOTE_PROTOCOL_CURRENT_VERSION, RemoteAuthenticatedSession, RemoteRequestEffect,
    RemoteRequestEnvelope, RemoteRequestScope, RemoteWireRequest, RemoteWireResponse, TraceContext,
    WorkspaceEntryKind, WorkspacePageDeclaration};
use yichen_interconnect::client::*;

use crate::{ConnectionStatus, FeedbackStage, RemoteClient, SourceSelection};

impl RemoteClient {
    pub fn refresh_workspace_page(&self, selection: &SourceSelection) -> Result<(), ClientError> {
        let _work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        let started = std::time::Instant::now();
        let result = (|| {
            let record = {
                let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
                Self::check_locked(&inner, &scope)?;
                let source = inner.sources.get(&scope.workspace_id).ok_or("remote.request_context_changed")?;
                if source.status != ConnectionStatus::Connected { return Err("client.source_disconnected".into()); }
                source.record.clone()
            };
            let binding = self.binding(&scope);
            // This explicit metadata retry never logs in or grants a missing capability.
            let session = self.core.sessions.cached(binding.workspace_id, binding.person_id, binding.device_id,
                &record.license.claims.tls_certificate_sha256, unix_time_ms()?)?
                .filter(|session| session_matches_member_card(binding.workspace_id, record.member_card.as_ref(), session))
                .ok_or("server.account_login_required")?;
            let request = page_request(&session, unix_time_ms()?)?;
            let mut connection = self.checkout(&scope, &session)?;
            self.check(&scope)?;
            let response = exchange(&mut connection, RemoteWireRequest::Session { request: Box::new(request.clone()) })?;
            let page = page_result(&request, &session, response)?;
            let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
            Self::check_locked(&inner, &scope)?;
            let now = unix_time_ms()?;
            let current = self.core.sessions.cached(binding.workspace_id, binding.person_id, binding.device_id,
                &record.license.claims.tls_certificate_sha256, now)?;
            let source = inner.sources.get_mut(&scope.workspace_id).ok_or("remote.request_context_changed")?;
            if source.status != ConnectionStatus::Connected || source.record.license != record.license
                || source.record.member_card != record.member_card
                || !current.as_ref().is_some_and(|current| current.session_id == session.session_id
                    && session_matches_member_card(binding.workspace_id, source.record.member_card.as_ref(), current)) {
                return Err("remote.request_context_changed".into());
            }
            self.core.sessions.mark_success(&session, now)?;
            let previous = source.record.page.replace(page);
            if let Err(error) = inner.sources.save(&scope.material.directory) {
                // The same source CAS and mutex still hold; restore only this page, not the old whole record.
                if let Some(source) = inner.sources.get_mut(&scope.workspace_id) { source.record.page = previous; }
                return Err(error.into());
            }
            drop(inner);
            connection.finish_success();
            Ok(())
        })();
        self.core.diagnostics.record(FeedbackStage::Refresh, result.as_ref().map(|_| ()).map_err(|error: &ClientError| error.code()),
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        result
    }
}

fn page_request(session: &RemoteAuthenticatedSession, now: u64) -> Result<RemoteRequestEnvelope<Value>, &'static str> {
    session.validate().map_err(|_| "remote.session_invalid")?;
    if !session.granted_capabilities.iter().any(|cap| cap == "workspace.read" || cap == "workspace.page.read") {
        return Err("remote.capability_forbidden");
    }
    let request = RemoteRequestEnvelope { protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
        trace: TraceContext::root(random_hex::<16>()?, random_hex::<8>()?).map_err(|_| "remote.trace_unavailable")?,
        request_id: random_hex::<16>()?, workspace_id: session.workspace_id.clone(),
        scope: RemoteRequestScope::Session { session_id: session.session_id.clone() }, operation: "workspace.page.get".into(),
        effect: RemoteRequestEffect::ReadOnly, client_time_unix_ms: now, payload: serde_json::json!({}), idempotency: None };
    request.validate_wire_size().map_err(|_| "remote.request_invalid")?;
    Ok(request)
}

fn page_result(request: &RemoteRequestEnvelope<Value>, session: &RemoteAuthenticatedSession,
    response: RemoteWireResponse) -> Result<WorkspacePageDeclaration, ClientError> {
    let page: WorkspacePageDeclaration = serde_json::from_value(session_response(request, response)?)
        .map_err(|_| "remote.workspace_page_invalid")?;
    page.validate().map_err(|_| "remote.workspace_page_invalid")?;
    if page.kind != WorkspaceEntryKind::Server || page.workspace_id != session.workspace_id
        || request.workspace_id != session.workspace_id
        || !matches!(&request.scope, RemoteRequestScope::Session { session_id } if *session_id == session.session_id) {
        return Err("remote.workspace_page_binding_invalid".into());
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{REMOTE_AUTH_SESSION_SCHEMA_VERSION, RemoteAuthenticatedSessionKind,
        RemoteResponseEnvelope, RemoteResponseOutcome, WORKSPACE_PAGE_SCHEMA_VERSION};

    #[test]
    fn explicit_page_refresh_is_readonly_and_rejects_unbound_or_nonserver_results() {
        let now = 1_800_000_000_000;
        let mut session = RemoteAuthenticatedSession { schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION, session_id: "1".repeat(32),
            kind: RemoteAuthenticatedSessionKind::ServerMember, server_id: Some("2".repeat(32)), workspace_id: "3".repeat(32),
            person_id: "4".repeat(64), device_id: "5".repeat(32), member_id: Some("6".repeat(32)),
            granted_capabilities: vec!["pixel_room.read".into(), "workspace.read".into()], policy_generation: 1,
            created_at_unix_ms: now, idle_expires_at_unix_ms: now + 60_000, expires_at_unix_ms: now + 60_000 };
        let request = page_request(&session, now).unwrap();
        assert_eq!(request.operation, "workspace.page.get");
        assert_eq!(request.effect, RemoteRequestEffect::ReadOnly);
        assert!(request.idempotency.is_none());
        let page = WorkspacePageDeclaration { schema_version: WORKSPACE_PAGE_SCHEMA_VERSION, workspace_id: session.workspace_id.clone(),
            display_name: "Synthetic source".into(), public_description: None, kind: WorkspaceEntryKind::Server,
            fixed_modules: vec![], components: vec![], channels: vec![], missing_components: vec![] };
        let reply = |page: &WorkspacePageDeclaration, request_id: String| RemoteWireResponse::Session { response: Box::new(RemoteResponseEnvelope {
            protocol_version: request.protocol_version, trace: request.trace.clone(), request_id, server_time_unix_ms: now,
            outcome: RemoteResponseOutcome::Succeeded { data: serde_json::to_value(page).unwrap() }, idempotency: None }) };
        assert_eq!(page_result(&request, &session, reply(&page, request.request_id.clone())).unwrap(), page);
        assert!(page_result(&request, &session, reply(&page, "7".repeat(32))).is_err());
        let mut foreign = page.clone(); foreign.workspace_id = "8".repeat(32);
        assert!(page_result(&request, &session, reply(&foreign, request.request_id.clone())).is_err());
        foreign = page.clone(); foreign.kind = WorkspaceEntryKind::LocalPersonal;
        assert!(page_result(&request, &session, reply(&foreign, request.request_id.clone())).is_err());
        let mut replaced = session.clone(); replaced.session_id = "9".repeat(32);
        assert!(page_result(&request, &replaced, reply(&page, request.request_id.clone())).is_err());
        session.granted_capabilities = vec!["pixel_room.read".into()];
        assert_eq!(page_request(&session, now).unwrap_err(), "remote.capability_forbidden");
    }
}
