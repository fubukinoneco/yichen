use serde::{Deserialize, Serialize};
use serde_json::Value;
use yichen_contracts::{RemoteRequestEnvelope, RemoteWireRequest, RemoteWireResponse, ServerAccountManagementRequest};
use yichen_interconnect::client::*;

use crate::{FeedbackStage, state::{BeforeScopeChange, ConnectionStatus, RemoteClient, Scope, SourceSelection}};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogoutFactStatus { Pending, Superseded }

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LogoutFact {
    pub state: LogoutFactStatus,
    request_id: String,
    operation_key: String,
    fingerprint: String,
    member_id: String,
    source_revision: String,
    issued_at_unix_ms: u64,
}

impl LogoutFact {
    fn new(scope: &Scope, request: &RemoteRequestEnvelope<Value>, member: &str) -> Result<Self, &'static str> {
        let idempotency = request.idempotency.as_ref().ok_or("remote.idempotency_required")?;
        let fact = Self { state: LogoutFactStatus::Pending, request_id: request.request_id.clone(),
            operation_key: idempotency.key.clone(), fingerprint: idempotency.request_fingerprint.clone(),
            member_id: member.into(), source_revision: scope.source_revision.clone(), issued_at_unix_ms: request.client_time_unix_ms };
        fact.validate()?;
        Ok(fact)
    }

    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        let hex = |value: &str, length: usize| value.len() == length
            && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && value.bytes().any(|byte| byte != b'0');
        if !hex(&self.request_id, 32) || !hex(&self.operation_key, 32) || !hex(&self.fingerprint, 64)
            || !hex(&self.member_id, 32) || !hex(&self.source_revision, 32) || self.issued_at_unix_ms == 0 {
            return Err("client.source_metadata_invalid");
        }
        Ok(())
    }

    fn matches(&self, scope: &Scope, request: &RemoteRequestEnvelope<Value>) -> bool {
        self.state == LogoutFactStatus::Pending && self.source_revision == scope.source_revision
            && self.request_id == request.request_id && request.idempotency.as_ref().is_some_and(|idempotency|
                idempotency.key == self.operation_key && idempotency.request_fingerprint == self.fingerprint)
    }

    pub(crate) fn supersede(&mut self) { self.state = LogoutFactStatus::Superseded; }
}

impl RemoteClient {
    pub(crate) fn prepare_logout(&self, scope: &Scope, request: &RemoteRequestEnvelope<Value>, member: &str) -> Result<(), &'static str> {
        let fact = LogoutFact::new(scope, request, member)?;
        let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        Self::check_locked(&inner, scope)?;
        let source = inner.sources.get_mut(&scope.workspace_id).ok_or("remote.request_context_changed")?;
        if source.record.logout_fact.as_ref().is_some_and(|fact| fact.state == LogoutFactStatus::Pending) {
            return Err("remote.effect_unknown");
        }
        let previous = source.record.logout_fact.replace(fact);
        let previous_status = source.status;
        source.status = ConnectionStatus::EffectUnknown;
        if let Err(error) = inner.sources.save(&scope.material.directory) {
            // No request has been sent. A possibly completed disk write remains conservative on restart.
            let source = inner.sources.get_mut(&scope.workspace_id).ok_or("remote.request_context_changed")?;
            source.record.logout_fact = previous;
            source.status = previous_status;
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn finish_logout(&self, scope: &Scope, request: &RemoteRequestEnvelope<Value>, member: &str) -> Result<(), &'static str> {
        let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        Self::check_locked(&inner, scope)?;
        let source = inner.sources.get_mut(&scope.workspace_id).ok_or("remote.request_context_changed")?;
        if !source.record.logout_fact.as_ref().is_some_and(|fact| fact.matches(scope, request) && fact.member_id == member) {
            return Err("remote.request_context_changed");
        }
        source.record.logout_fact = None;
        source.status = ConnectionStatus::LoginRequired;
        source.record.page = None;
        source.revision = random_hex::<16>()?;
        self.core.sessions.disconnect(&scope.workspace_id)?;
        self.core.pool.invalidate_source(&scope.workspace_id);
        // Remote success was verified before entering this local durability/cleanup boundary.
        inner.sources.save(&scope.material.directory)?;
        let result = self.delete_grant(scope, member);
        drop(inner);
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        self.core.native_file_picker.revoke_source(&scope.workspace_id);
        result
    }

    pub(crate) fn reconcile_logout_reply(&self, scope: &Scope, request: &RemoteRequestEnvelope<Value>, member: &str,
        reply: Result<RemoteWireResponse, ClientError>) -> Result<(), ClientError> {
        match reply.and_then(|response| account_management_result(request, member, response)) {
            Ok(_) => self.finish_logout(scope, request, member).map_err(ClientError::from),
            // The existing account owner has no durable query receipt; even a valid failure
            // can be a commit error. No unverified post-send result clears the original fact.
            Err(_) => Err("remote.effect_unknown".into()),
        }
    }

    pub fn logout_account(&self, selection: &SourceSelection) -> Result<(), ClientError> {
        self.logout_account_before(selection, &|_, _| {})
    }

    pub(crate) fn logout_account_before(&self, selection: &SourceSelection, before: BeforeScopeChange<'_>) -> Result<(), ClientError> {
        let _work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        {
            let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
            Self::check_locked(&inner, &scope)?;
            if inner.sources.get(&scope.workspace_id).is_some_and(|source|
                source.record.logout_fact.as_ref().is_some_and(|fact| fact.state == LogoutFactStatus::Pending)) {
                return Err("remote.effect_unknown".into());
            }
        }
        let session = self.authenticated_session(&scope, None)?;
        let member = session.member_id.as_deref().ok_or("remote.authentication_binding_invalid")?;
        let request = account_management_request(&ServerAccountManagementRequest::Logout { all_devices: false }, &session, unix_time_ms()?)?;
        before(&scope.epoch, Some(&scope));
        let mut connection = self.checkout(&scope, &session)?;
        let started = std::time::Instant::now();
        self.prepare_logout(&scope, &request, member)?;
        let reply = exchange(&mut connection, RemoteWireRequest::Session { request: Box::new(request.clone()) });
        let result = self.reconcile_logout_reply(&scope, &request, member, reply);
        self.core.diagnostics.record(FeedbackStage::Logout, result.as_ref().map(|_| ()).map_err(|error| error.code()),
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        // Logout retires the session; never return this control lease to the idle pool.
        result
    }
}
