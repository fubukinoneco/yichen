use base64ct::{Base64UrlUnpadded, Encoding};
use std::time::Instant;
use std::sync::TryLockError;
use yichen_contracts::{RemoteAuthenticatedSession, RemoteChallengeProof, RemoteHandshakeChallenge,
    RemoteHandshakeHello, ServerAccountAuthentication, ServerAccountGrant};
use yichen_interconnect::{RemoteTlsClient, RemoteTransportTimeouts, client::*};

use crate::state::{RemoteClient, Scope};

struct NativeAuthentication<'a> { client: &'a RemoteClient, scope: &'a Scope, deadline: Option<Instant> }

pub(crate) fn check_network_deadline(deadline: Option<Instant>) -> Result<(), &'static str> {
    if deadline.is_some_and(|deadline| deadline <= Instant::now()) { Err("remote.request_timeout") } else { Ok(()) }
}

impl MemberAuthenticationPort for NativeAuthentication<'_> {
    fn check_current(&self, person: &str, device: &str) -> Result<(), &'static str> {
        check_network_deadline(self.deadline)?;
        self.client.check(self.scope)?;
        if self.scope.material.identity.identity().person_id().as_str() != person
            || self.scope.material.device.license().device_id().as_str() != device {
            return Err("remote.request_context_changed");
        }
        Ok(())
    }
    fn challenge_proof(&self, hello: &RemoteHandshakeHello, challenge: &RemoteHandshakeChallenge)
        -> Result<RemoteChallengeProof, &'static str> {
        self.check_current(&hello.person_id, &hello.device_id)?;
        let proof = yichen_interconnect::create_device_challenge_proof(hello, challenge,
            &self.scope.material.device, unix_time_ms()?).map_err(|_| "remote.challenge_proof_failed")?;
        self.client.check(self.scope)?;
        Ok(proof)
    }
    fn persist_grant(&self, workspace: &str, grant: &ServerAccountGrant) -> Result<(), &'static str> {
        check_network_deadline(self.deadline)?;
        if workspace != self.scope.workspace_id { return Err("remote.request_context_changed"); }
        // Serialize only the physical write with forget/scope replacement, never network I/O.
        let inner = self.client.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        RemoteClient::check_locked(&inner, self.scope)?;
        let started = Instant::now();
        let result = persist_account_grant(&self.client.binding(self.scope), grant, None, unix_time_ms()?,
            self.client.core.account_store.as_ref());
        self.client.core.diagnostics.record(crate::FeedbackStage::ProtectedSecretWrite, result,
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        result
    }
}

impl RemoteClient {
    #[cfg(test)]
    pub(crate) fn persist_grant_for_test(&self, scope: &Scope, grant: &ServerAccountGrant) -> Result<(), &'static str> {
        NativeAuthentication { client: self, scope, deadline: None }.persist_grant(&scope.workspace_id, grant)
    }

    pub(crate) fn binding<'a>(&self, scope: &'a Scope) -> AccountCredentialBinding<'a> {
        AccountCredentialBinding {
            person_id: scope.material.identity.identity().person_id().as_str(),
            device_id: scope.material.device.license().device_id().as_str(),
            workspace_id: &scope.workspace_id,
        }
    }

    pub(crate) fn authenticated_session(&self, scope: &Scope,
        password: Option<ServerAccountAuthentication>) -> Result<RemoteAuthenticatedSession, ClientError> {
        self.authenticated_session_until(scope, password, None)
    }

    pub(crate) fn authenticated_session_until(&self, scope: &Scope,
        password: Option<ServerAccountAuthentication>, deadline: Option<Instant>) -> Result<RemoteAuthenticatedSession, ClientError> {
        check_network_deadline(deadline)?;
        let explicit_password = password.is_some();
        self.check(scope)?;
        let binding = self.binding(scope);
        let gate = self.core.sessions.authentication_gate(binding.workspace_id, binding.person_id, binding.device_id)?;
        let _authentication = if deadline.is_some() {
            gate.try_lock().map_err(|error| match error { TryLockError::WouldBlock => "remote.control_busy", TryLockError::Poisoned(_) => "remote.session_cache_unavailable" })?
        } else { gate.lock().map_err(|_| "remote.session_cache_unavailable")? };
        self.check(scope)?;
        let record = {
            let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
            Self::check_locked(&inner, scope)?;
            let source = inner.sources.get(&scope.workspace_id).ok_or("client.source_required")?;
            if !matches!(source.status, crate::ConnectionStatus::Connecting | crate::ConnectionStatus::Connected | crate::ConnectionStatus::Offline) {
                return Err("client.source_disconnected".into());
            }
            source.record.clone()
        };
        if password.is_none()
            && let Some(cached) = self.core.sessions.cached(binding.workspace_id, binding.person_id, binding.device_id,
                &record.license.claims.tls_certificate_sha256, unix_time_ms()?)?
            && session_matches_member_card(binding.workspace_id, record.member_card.as_ref(), &cached) {
            return Ok(cached);
        }
        let account_auth = match password {
            Some(auth) => { auth.validate().map_err(|_| "server.account_action_invalid")?; Some(auth) }
            None => {
                let started = Instant::now();
                let result = load_account_authentication(&binding, record.member_card.as_ref(), None,
                    unix_time_ms()?, self.core.account_store.as_ref());
                self.core.diagnostics.record(crate::FeedbackStage::ProtectedSecretRead, result.as_ref().map(|_| ()).map_err(|code| *code),
                    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
                result?
            },
        };
        check_network_deadline(deadline)?;
        let pinned = if record.member_card.is_some() {
            yichen_interconnect::verify_known_server_license(&record.license)
        } else { yichen_interconnect::verify_server_license(&record.license, unix_time_ms()?) }
            .map_err(|_| "server.invitation_invalid")?;
        let hello = member_hello(binding.person_id, binding.device_id, binding.workspace_id,
            vec!["conversation.read".into(), "conversation.write".into(), "forum.read".into(), "forum.write".into(),
                "pixel_room.presence".into(), "pixel_room.read".into(), LOCAL_FILES_METADATA_CAPABILITY.into(), "workspace.read".into()], unix_time_ms()?)?;
        let license = scope.material.device.license().to_bytes().map_err(|_| "client.device_unavailable")?;
        let input = MemberAuthenticationInput { hello, server_license: record.license.clone(),
            device_license_base64: Base64UrlUnpadded::encode_string(&license),
            member_card: record.member_card, join_password: None, account_auth };
        let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
            .map_err(|_| "remote.client_configuration_failed")?;
        let mut connection = match deadline {
            Some(deadline) => client.connect_candidates_before(&record.license.claims.candidate_addresses, deadline),
            None => client.connect_candidates(&record.license.claims.candidate_addresses),
        }
            .map_err(|error| {
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                self.observe_receiver_workspace_connect_failure(scope, None, error.kind());
                transport_error_code(error.kind())
            })?;
        connection.set_request_deadline(deadline);
        let result = authenticate_member_with(input, &NativeAuthentication { client: self, scope, deadline }, |request| {
            let response = exchange_raw_observed(&mut connection, &request, &random_hex::<16>()?, &mut |event| {
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                self.observe_receiver_workspace_transport_failure(scope, None, event);
            })?;
            match response {
                yichen_contracts::RemoteWireResponse::Failure { error } => Err(ClientError::Remote(error)),
                response => Ok(response),
            }
        });
        let _ = connection.shutdown();
        let result = result?;
        check_network_deadline(deadline)?;
        self.check(scope)?;
        let now = unix_time_ms()?;
        let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        Self::check_locked(&inner, scope)?;
        let source = inner.sources.get_mut(&scope.workspace_id).ok_or("remote.request_context_changed")?;
        source.record.member_card = result.member_card;
        source.record.page = Some(result.workspace_page);
        if explicit_password && let Some(fact) = &mut source.record.logout_fact {
            fact.supersede();
        }
        source.status = crate::ConnectionStatus::Connected;
        inner.sources.save(&scope.material.directory)?;
        self.core.sessions.remember(&record.license.claims.tls_certificate_sha256, result.session.clone(), now)?;
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        if let Some(fact) = Self::receiver_reconnect_success_locked(&inner, scope, &result.session, now) {
            self.core.native_file_owner.receiver_reconnects().note(fact);
        }
        Ok(result.session)
    }
}
