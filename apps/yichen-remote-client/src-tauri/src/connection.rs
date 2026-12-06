use sha2::{Digest, Sha256};
use yichen_contracts::{RemoteAuthenticatedSession, RemoteRegistrationSecret,
    ServerAccountAuthentication, WorkspaceInvitation};
use yichen_interconnect::{ControlLane, PinnedServerCertificate, RemoteControlKey, RemoteControlLease, client::*};

use crate::{FeedbackStage, metadata::SourceRecord, state::{ConnectionStatus, RemoteClient, Scope, SourceSelection}};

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

    fn begin_connection(&self, selection: &SourceSelection, explicit_password: bool) -> Result<Scope, &'static str> {
        let scope = self.selected_scope(selection)?;
        let workspace = &scope.workspace_id;
        let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        Self::check_locked(&inner, &scope)?;
        let source = inner.sources.get_mut(workspace).ok_or("client.source_required")?;
        if source.record.logout_fact.as_ref().is_some_and(|fact| fact.state == crate::LogoutFactStatus::Pending)
            && !explicit_password { return Err("remote.effect_unknown"); }
        source.revision = random_hex::<16>()?;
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
        let _work = self.admit()?;
        let scope = self.begin_connection(selection, false)?;
        self.complete_connection(&scope, None)
    }

    pub fn login(&self, selection: &SourceSelection, account_name: String, password: RemoteRegistrationSecret) -> Result<(), ClientError> {
        let _work = self.admit()?;
        let auth = ServerAccountAuthentication::Password { account_name, password };
        auth.validate().map_err(|_| "server.account_action_invalid")?;
        let scope = self.begin_connection(selection, true)?;
        self.complete_connection(&scope, Some(auth))
    }

    fn complete_connection(&self, scope: &Scope, password: Option<ServerAccountAuthentication>) -> Result<(), ClientError> {
        let started = std::time::Instant::now();
        let result = self.authenticated_session(scope, password).map(|_| ());
        if let Err(error) = &result { self.record_failure(scope, error.code()); }
        self.core.diagnostics.record(FeedbackStage::Authenticate, result.as_ref().map(|_| ()).map_err(|error| error.code()),
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        result
    }

    pub(crate) fn record_failure(&self, scope: &Scope, code: &str) {
        if let Ok(mut inner) = self.core.inner.lock() && Self::check_locked(&inner, scope).is_ok()
            && let Some(source) = inner.sources.get_mut(&scope.workspace_id) {
            source.status = match code {
                "server.account_login_required" => ConnectionStatus::LoginRequired,
                "remote.effect_unknown" => ConnectionStatus::EffectUnknown,
                "remote.control_busy" | "remote.request_timeout" | "remote.request_send_failed" | "remote.response_receive_failed" | "remote.connection_failed"
                | "remote.port_closed_or_unreachable" | "remote.connection_timed_out" | "remote.name_resolution_failed" => ConnectionStatus::Offline,
                _ => ConnectionStatus::Rejected,
            };
        }
    }

    pub fn disconnect(&self, selection: &SourceSelection) -> Result<(), &'static str> {
        let scope = self.selected_scope(selection)?;
        let workspace = &scope.workspace_id;
        let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        Self::check_locked(&inner, &scope)?;
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        let interrupted = yichen_interconnect::binary_data::BinaryRangeTransportEvent::observe_now()
            .and_then(|event| Self::receiver_workspace_interruption_locked(&inner, &scope, None, event));
        let source = inner.sources.get_mut(workspace).ok_or("client.source_required")?;
        source.revision = random_hex::<16>()?;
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
        let scope = self.selected_scope(selection)?;
        let workspace = &scope.workspace_id;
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
