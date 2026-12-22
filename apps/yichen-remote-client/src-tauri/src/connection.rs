use sha2::{Digest, Sha256};
use yichen_contracts::{RemoteAuthenticatedSession, RemoteRegistrationSecret,
    ServerAccountAuthentication, WorkspaceInvitation};
use yichen_interconnect::{ControlLane, PinnedServerCertificate, RemoteControlKey, RemoteControlLease, client::*};

use crate::{FeedbackStage, metadata::SourceRecord, state::{BeforeScopeChange, ConnectionStatus, RemoteClient, Scope, SourceSelection}};

pub(crate) fn is_local_tls_timeout(error: &ClientError) -> bool {
    matches!(error, ClientError::Local(code)
        if *code == transport_error_code(yichen_interconnect::RemoteTransportErrorKind::TlsHandshakeTimedOut))
}

fn failure_status(error: &ClientError) -> ConnectionStatus {
    if is_local_tls_timeout(error) { return ConnectionStatus::Offline; }
    match error.code() {
        "server.account_login_required" => ConnectionStatus::LoginRequired,
        "remote.effect_unknown" => ConnectionStatus::EffectUnknown,
        "remote.control_busy" | "remote.request_timeout" | "remote.request_send_failed" | "remote.response_receive_failed" | "remote.connection_failed"
        | "remote.port_closed_or_unreachable" | "remote.connection_timed_out" | "remote.name_resolution_failed" => ConnectionStatus::Offline,
        _ => ConnectionStatus::Rejected,
    }
}

impl RemoteClient {
    pub fn add_source(&self, expected_epoch: &str, invitation: &str) -> Result<String, &'static str> {
        let WorkspaceInvitation::Server { server_license } = yichen_interconnect::decode_invitation_code(invitation)
            .map_err(|_| "workspace.invitation_invalid")? else { return Err("workspace.invitation_target_mismatch"); };
        yichen_interconnect::verify_server_license(&server_license, unix_time_ms()?)
            .map_err(|_| "server.invitation_invalid")?;
        let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        if inner.stopped { return Err("client.stopped"); }
        if inner.epoch != expected_epoch { return Err("remote.request_context_changed"); }
        let material = inner.identity.clone().ok_or("client.identity_required")?;
        let workspace = inner.sources.insert(SourceRecord { license: server_license, member_card: None, page: None, logout_fact: None })?;
        inner.sources.save(&material.directory)?;
        Ok(workspace)
    }

    fn begin_connection(&self, selection: &SourceSelection, explicit_password: bool, before: BeforeScopeChange<'_>) -> Result<Scope, &'static str> {
        let scope = self.selected_scope(selection)?;
        let workspace = &scope.workspace_id;
        let check = |inner: &crate::state::Inner| {
            Self::check_locked(inner, &scope)?;
            let source = inner.sources.get(workspace).ok_or("client.source_required")?;
            if source.record.logout_fact.as_ref().is_some_and(|fact| fact.state == crate::LogoutFactStatus::Pending)
                && !explicit_password { return Err("remote.effect_unknown"); }
            Ok(())
        };
        {
            let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
            check(&inner)?;
        }
        let revision = random_hex::<16>()?;
        before(&scope.epoch, Some(&scope));
        let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        check(&inner)?;
        let source = inner.sources.get_mut(workspace).ok_or("client.source_required")?;
        source.revision = revision;
        source.status = ConnectionStatus::Connecting;
        self.core.sessions.disconnect(workspace)?;
        self.core.pool.invalidate_source(workspace);
        let next = Scope { source_revision: source.revision.clone(), ..scope };
        drop(inner);
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        self.core.native_file_picker.revoke_source(&next.workspace_id);
        Ok(next)
    }

    pub fn connect(&self, selection: &SourceSelection) -> Result<(), ClientError> {
        self.connect_before(selection, &|_, _| {})
    }

    pub(crate) fn connect_before(&self, selection: &SourceSelection, before: BeforeScopeChange<'_>) -> Result<(), ClientError> {
        let _work = self.admit()?;
        let scope = self.begin_connection(selection, false, before)?;
        self.complete_connection(&scope, None)
    }

    pub fn login(&self, selection: &SourceSelection, account_name: String, password: RemoteRegistrationSecret) -> Result<(), ClientError> {
        self.login_before(selection, account_name, password, &|_, _| {})
    }

    pub(crate) fn login_before(&self, selection: &SourceSelection, account_name: String, password: RemoteRegistrationSecret,
        before: BeforeScopeChange<'_>) -> Result<(), ClientError> {
        let _work = self.admit()?;
        let auth = ServerAccountAuthentication::Password { account_name, password };
        auth.validate().map_err(|_| "server.account_action_invalid")?;
        let scope = self.begin_connection(selection, true, before)?;
        self.complete_connection(&scope, Some(auth))
    }

    fn complete_connection(&self, scope: &Scope, password: Option<ServerAccountAuthentication>) -> Result<(), ClientError> {
        let started = std::time::Instant::now();
        let result = self.authenticated_session(scope, password).map(|_| ());
        if let Err(error) = &result { self.record_failure(scope, error); }
        self.core.diagnostics.record(FeedbackStage::Authenticate, result.as_ref().map(|_| ()).map_err(|error| error.code()),
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        result
    }

    pub(crate) fn record_failure(&self, scope: &Scope, error: &ClientError) {
        if let Ok(mut inner) = self.core.inner.lock() && Self::check_locked(&inner, scope).is_ok()
            && let Some(source) = inner.sources.get_mut(&scope.workspace_id) {
            source.status = failure_status(error);
        }
    }

    pub fn disconnect(&self, selection: &SourceSelection) -> Result<(), &'static str> {
        self.disconnect_before(selection, &|_, _| {})
    }

    pub(crate) fn disconnect_before(&self, selection: &SourceSelection, before: BeforeScopeChange<'_>) -> Result<(), &'static str> {
        let scope = self.selected_scope(selection)?;
        let workspace = &scope.workspace_id;
        let revision = random_hex::<16>()?;
        before(&scope.epoch, Some(&scope));
        let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        Self::check_locked(&inner, &scope)?;
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        let interrupted = yichen_interconnect::binary_data::BinaryRangeTransportEvent::observe_now()
            .and_then(|event| Self::receiver_workspace_interruption_locked(&inner, &scope, None, event));
        let source = inner.sources.get_mut(workspace).ok_or("client.source_required")?;
        source.revision = revision;
        source.status = ConnectionStatus::Disconnected;
        self.core.sessions.disconnect(workspace)?;
        self.core.pool.invalidate_source(workspace);
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        if let Some(fact) = interrupted { self.core.native_file_owner.receiver_reconnects().note_workspace_interruption(fact); }
        drop(inner);
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        self.core.native_file_picker.revoke_source(workspace);
        Ok(())
    }

    pub(crate) fn delete_grant(&self, scope: &Scope, member: &str) -> Result<(), &'static str> {
        let binding = self.binding(scope);
        self.core.account_store.delete(&credential_reference(binding.person_id, binding.device_id, binding.workspace_id, member)?)
    }

    pub fn forget(&self, selection: &SourceSelection) -> Result<(), &'static str> {
        self.forget_before(selection, &|_, _| {})
    }

    pub(crate) fn forget_before(&self, selection: &SourceSelection, before: BeforeScopeChange<'_>) -> Result<(), &'static str> {
        let scope = self.selected_scope(selection)?;
        let workspace = &scope.workspace_id;
        before(&scope.epoch, Some(&scope));
        let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        Self::check_locked(&inner, &scope)?;
        let material = inner.identity.clone().ok_or("client.identity_required")?;
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        let interrupted = yichen_interconnect::binary_data::BinaryRangeTransportEvent::observe_now()
            .and_then(|event| Self::receiver_workspace_interruption_locked(&inner, &scope, None, event));
        let source = inner.sources.get(workspace).ok_or("client.source_required")?;
        if let Some(card) = &source.record.member_card { self.delete_grant(&scope, &card.claims.member_id)?; }
        inner.sources.remove(workspace);
        inner.sources.save(&material.directory)?;
        self.core.sessions.disconnect(workspace)?;
        self.core.pool.invalidate_source(workspace);
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        if let Some(fact) = interrupted { self.core.native_file_owner.receiver_reconnects().note_workspace_interruption(fact); }
        drop(inner);
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        self.core.native_file_picker.revoke_source(workspace);
        Ok(())
    }

    pub(crate) fn checkout(&self, scope: &Scope, session: &RemoteAuthenticatedSession) -> Result<RemoteControlLease, ClientError> {
        self.checkout_until(scope, session, None)
    }

    pub(crate) fn checkout_until(&self, scope: &Scope, session: &RemoteAuthenticatedSession, deadline: Option<std::time::Instant>) -> Result<RemoteControlLease, ClientError> {
        self.checkout_with_pin_until(scope, session, deadline).map(|(connection, _)| connection)
    }

    pub(crate) fn checkout_with_pin_until(&self, scope: &Scope, session: &RemoteAuthenticatedSession,
        deadline: Option<std::time::Instant>) -> Result<(RemoteControlLease, PinnedServerCertificate), ClientError> {
        crate::authentication::check_network_deadline(deadline)?;
        let record = {
            let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
            Self::check_locked(&inner, scope)?;
            inner.sources.get(&scope.workspace_id).ok_or("client.source_required")?.record.clone()
        };
        let binding = self.binding(scope);
        if session.workspace_id != binding.workspace_id || session.person_id != binding.person_id
            || session.device_id != binding.device_id {
            return Err("remote.request_context_changed".into());
        }
        if unix_time_ms()? >= session.expires_at_unix_ms { return Err("remote.session_expired".into()); }
        let pinned = yichen_interconnect::verify_known_server_license(&record.license).map_err(|_| "server.invitation_invalid")?;
        let key = RemoteControlKey { source_id: session.workspace_id.clone(),
            principal_id: session.member_id.clone().ok_or("remote.authentication_binding_invalid")?,
            device_id: session.device_id.clone(), identity_epoch: format!("{}:{}", scope.epoch, scope.source_revision),
            session_binding_digest: format!("{:x}", Sha256::digest(session.session_id.as_bytes())), lane: ControlLane::Control };
        let connection = match deadline {
            Some(deadline) => self.core.pool.checkout_until(key, &pinned, &record.license.claims.candidate_addresses, deadline),
            None => self.core.pool.checkout(key, &pinned, &record.license.claims.candidate_addresses),
        }.map_err(|error| match error {
                yichen_interconnect::ControlPoolError::Busy => ClientError::Local("remote.control_busy"),
                yichen_interconnect::ControlPoolError::Connect(kind) => {
                    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                    self.observe_receiver_workspace_connect_failure(scope, Some(session), kind);
                    ClientError::Local(transport_error_code(kind))
                },
                _ => ClientError::Local("remote.client_configuration_failed"),
            })?;
        Ok((connection, pinned))
    }

}

#[cfg(test)]
mod failure_tests {
    use super::*;
    use yichen_interconnect::RemoteTransportErrorKind::{TlsHandshakeFailed, TlsHandshakeTimedOut};

    #[test]
    fn tls_timeout_eligible_for_maintenance_without_retrying_tls_or_account_rejection() {
        use yichen_contracts::{ErrorCategory, ErrorEnvelope, ErrorSeverity, Retryability};
        let local = |kind| ClientError::Local(transport_error_code(kind));
        let rejected = |code: &str| ClientError::Remote(Box::new(ErrorEnvelope::new(code, ErrorCategory::Authorization,
            format!("error.{code}"), Retryability::Never, ErrorSeverity::Error, "1".repeat(32)).unwrap()));
        assert!(failure_status(&local(TlsHandshakeTimedOut)) == ConnectionStatus::Offline,
            "local TLS timeout must reach the maintenance schedule");
        assert!(failure_status(&local(TlsHandshakeFailed)) == ConnectionStatus::Rejected);
        assert!(failure_status(&rejected("remote.authentication_rejected")) == ConnectionStatus::Rejected);
        assert!(failure_status(&rejected(transport_error_code(TlsHandshakeTimedOut))) == ConnectionStatus::Rejected);
        assert!(failure_status(&"server.account_login_required".into()) == ConnectionStatus::LoginRequired);
        assert!(failure_status(&"remote.effect_unknown".into()) == ConnectionStatus::EffectUnknown);
    }

    #[test]
    fn loopback_tcp_reached_but_tls_stalled_remains_offline() {
        use std::{net::TcpListener, time::Duration};
        use yichen_interconnect::{RemoteTlsClient, RemoteTransportTimeouts, generate_tls_identity};
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = format!("https://{}", listener.local_addr().unwrap());
        let server_id = "1".repeat(32);
        let certificate = generate_tls_identity(&server_id).unwrap();
        let pin = PinnedServerCertificate::new(&server_id, certificate.certificate_der().to_vec(),
            certificate.fingerprint().clone()).unwrap();
        let transport = RemoteTlsClient::new(&pin, RemoteTransportTimeouts { read: Duration::from_millis(80),
            ..RemoteTransportTimeouts::default() }).unwrap();
        // TCP's accept queue is live, but this owned fixture never speaks TLS.
        let error = transport.connect_candidates(&[endpoint]).err().expect("stalled loopback handshake");
        assert_eq!(error.kind(), TlsHandshakeTimedOut);
        assert!(failure_status(&ClientError::Local(transport_error_code(error.kind()))) == ConnectionStatus::Offline);
    }
}
