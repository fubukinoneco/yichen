use super::*;
use crate::workspace_connections::ResolvedTargetLocator;
use serde::Serialize;
use serde_json::json;
use yichen_contracts::{
    PDI_CLIENT_CAPABILITIES, PDI_CLIENT_CLOCK_SKEW_MS, PDI_CLIENT_CREDENTIAL_DOMAIN,
    PDI_CLIENT_CREDENTIAL_LIFETIME_MS, PDI_CLIENT_CREDENTIAL_SCHEMA_VERSION,
    PDI_CLIENT_MAX_ONLINE_TTL_MS, PDI_CLIENT_SESSION_ABSOLUTE_MS, PDI_CLIENT_SESSION_IDLE_MS,
    PDI_CLIENT_VERSION, PDI_CLIENT_V3_VERSION, PDI_CLIENT_V3_CAPABILITIES,
    PdiClientAuthenticationResult, PdiClientCompletion, PdiClientCredential,
    PdiClientCredentialClaims, PdiClientPresentation, PdiClientPresentationKind,
};

#[path = "interconnect_pdi_client_relay.rs"]
mod relay;
use relay::validate_relay_result;

type Failure = (&'static str, bool);
const MAX_BINDINGS: usize = 64;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const ONLINE_RENEWAL_MARGIN: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientProtocol {
    Legacy,
    Relay,
}

impl ClientProtocol {
    fn version(self) -> &'static str {
        match self {
            Self::Legacy => PDI_CLIENT_VERSION,
            Self::Relay => PDI_CLIENT_V3_VERSION,
        }
    }

    fn capabilities(self) -> &'static [&'static str] {
        match self {
            Self::Legacy => PDI_CLIENT_CAPABILITIES,
            Self::Relay => PDI_CLIENT_V3_CAPABILITIES,
        }
    }
}

/// A captured native source, never browser-authored or deserialized authority.
#[derive(Clone)]
pub(crate) struct VerifiedPdiTarget {
    scope: AuthenticatedInterconnectScope,
    descriptor: PersonalWorkspaceDescriptor,
    locator: ResolvedTargetLocator,
    stable_namespace: String,
    request_fence: String,
}

impl VerifiedPdiTarget {
    pub(crate) fn host_source_ref(&self) -> yichen_contracts::PdiHostSourceRefV1 {
        yichen_contracts::PdiHostSourceRefV1 {
            person_id: self.owner_person_id().to_owned(),
            device_id: self.owner_device_id().to_owned(),
            source_workspace_id: self.workspace_id().to_owned(),
        }
    }
    pub(crate) fn receiver_source_ref(&self) -> yichen_contracts::PdiSoftwareSourceRefV1 {
        yichen_contracts::PdiSoftwareSourceRefV1 {
            person_id: self.scope.native.owner_person_id.clone(),
            device_id: self.scope.native.device_id.clone(),
            source_workspace_id: self.scope.native.personal_workspace_id.clone(),
            software_id: "beichen".into(),
        }
    }
    pub(crate) fn workspace_id(&self) -> &str {
        &self.descriptor.claims.workspace_id
    }
    pub(crate) fn owner_person_id(&self) -> &str {
        &self.descriptor.claims.person_id
    }
    pub(crate) fn owner_device_id(&self) -> &str {
        &self.descriptor.claims.owner_device_id
    }
    pub(crate) fn owner_device_public_key(&self) -> &str {
        &self.descriptor.claims.owner_device_public_key
    }
    pub(crate) fn display_name(&self) -> &str {
        &self.descriptor.claims.display_name
    }
    pub(crate) fn stable_namespace(&self) -> &str {
        &self.stable_namespace
    }
    pub(crate) fn request_fence(&self) -> &str {
        &self.request_fence
    }
}

#[derive(Serialize)]
struct StableBinding<'a> {
    native_person_id: &'a str,
    native_device_id: &'a str,
    native_device_public_key: &'a str,
    local_workspace_id: &'a str,
    local_database_binding: &'a str,
    remote_person_id: &'a str,
    remote_device_id: &'a str,
    remote_workspace_id: &'a str,
    remote_device_public_key: &'a str,
}

#[derive(Serialize)]
struct RequestBinding<'a> {
    stable_namespace: &'a str,
    identity_epoch: &'a str,
    identity_public_key: &'a str,
    descriptor_id: &'a str,
    descriptor_revision: u64,
    certificate_sha256: &'a str,
    locator_binding_id: &'a str,
    locator_revision: u64,
    strict_locator: bool,
    candidate_addresses: &'a [String],
}

fn binding_digest(domain: &[u8], binding: &impl Serialize) -> Result<String, &'static str> {
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update(serde_json::to_vec(binding).map_err(|_| "remote.request_context_changed")?);
    Ok(hex(&hash.finalize()))
}

fn target_bindings(
    scope: &AuthenticatedInterconnectScope,
    descriptor: &PersonalWorkspaceDescriptor,
    locator: &ResolvedTargetLocator,
) -> Result<(String, String), &'static str> {
    let claims = &descriptor.claims;
    let stable = binding_digest(
        b"yichen.pdi.client.pending-source.v1\0",
        &StableBinding {
            native_person_id: &scope.native.owner_person_id,
            native_device_id: &scope.native.device_id,
            native_device_public_key: &scope.device_public_key,
            local_workspace_id: &scope.native.personal_workspace_id,
            local_database_binding: scope.profile.workspace_database_key(),
            remote_person_id: &claims.person_id,
            remote_device_id: &claims.owner_device_id,
            remote_workspace_id: &claims.workspace_id,
            remote_device_public_key: &claims.owner_device_public_key,
        },
    )?;
    let request = binding_digest(
        b"yichen.pdi.client.request-fence.v1\0",
        &RequestBinding {
            stable_namespace: &stable,
            identity_epoch: &scope.epoch,
            identity_public_key: &scope.identity_public_key,
            descriptor_id: &claims.descriptor_id,
            descriptor_revision: claims.revision,
            certificate_sha256: &claims.tls_certificate_sha256,
            locator_binding_id: &locator.locator_binding_id,
            locator_revision: locator.locator_revision,
            strict_locator: locator.target_locator().is_some(),
            candidate_addresses: &locator.candidate_addresses,
        },
    )?;
    Ok((stable, request))
}

pub(crate) fn capture_verified_target(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    workspace_id: &str,
) -> Result<VerifiedPdiTarget, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let runtime = app.state::<DesktopInterconnectState>();
    identity.check_interconnect_scope(scope)?;
    if runtime.keepalive_stopped.load(Ordering::Acquire) {
        return Err("interconnect.runtime_stopped");
    }
    let known = WorkspaceConnectionStore::load(&scope.profile)?
        .into_iter()
        .find(|known| known.workspace_id == workspace_id)
        .ok_or("workspace.remote_projection_unavailable")?;
    if known.kind != WorkspaceEntryKind::TrustedDevice || known.personal_link_id.is_some() {
        return Err("conversation.personal.binding_invalid");
    }
    let descriptor = known
        .personal_workspace_descriptor
        .as_ref()
        .ok_or("personal.link_not_ready")?;
    if descriptor.claims.person_id != scope.native.owner_person_id
        || descriptor.claims.owner_device_id == scope.native.device_id
        || descriptor.claims.workspace_id != workspace_id
    {
        return Err("personal.workspace_descriptor_binding_invalid");
    }
    // resolve_known verifies the current bundle, original owner license and
    // latest signed descriptor before consulting native address preferences.
    let locator = target_locator::resolve_known(&identity, &runtime, scope, &known)?;
    let _ = pinned_personal_workspace_descriptor(descriptor)?;
    let (stable_namespace, request_fence) = target_bindings(scope, descriptor, &locator)?;
    identity.check_interconnect_scope(scope)?;
    Ok(VerifiedPdiTarget {
        scope: scope.clone(),
        descriptor: descriptor.clone(),
        locator,
        stable_namespace,
        request_fence,
    })
}

fn check_target(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
) -> Result<(), &'static str> {
    if scope.epoch != target.scope.epoch
        || scope.native != target.scope.native
        || scope.profile != target.scope.profile
        || scope.identity_public_key != target.scope.identity_public_key
        || scope.device_public_key != target.scope.device_public_key
    {
        return Err("remote.request_context_changed");
    }
    let current = capture_verified_target(app, scope, target.workspace_id())?;
    if current.request_fence != target.request_fence {
        return Err("remote.request_context_changed");
    }
    Ok(())
}

#[derive(Clone)]
struct SessionBinding {
    workspace_id: String,
    request_fence: String,
    protocol: ClientProtocol,
    session_id: String,
    idle_deadline: Instant,
    absolute_deadline: Instant,
    online_deadline: Instant,
    handshake_sequence: u64,
    endpoint: Option<SocketAddr>,
}

#[derive(Default)]
struct CacheBindings {
    epoch: u64,
    disabled: bool,
    entries: BTreeMap<String, SessionBinding>,
    relay_sources: BTreeMap<String, String>,
}

/// In-memory source selection fence. This is not serializable and grants no
/// identity or task authority; native admissions must validate both separately.
pub(crate) struct PdiSourceSelection {
    epoch: u64,
    stable_namespace: String,
    request_fence: String,
    protocol: ClientProtocol,
}

impl PdiSourceSelection {
    pub(crate) fn is_relay(&self) -> bool {
        self.protocol == ClientProtocol::Relay
    }

    fn capture(state: &CacheBindings, target: &VerifiedPdiTarget) -> Result<Self, &'static str> {
        if state.disabled { return Err("remote.session_cache_unavailable"); }
        Ok(Self {
            epoch: state.epoch,
            stable_namespace: target.stable_namespace.clone(),
            request_fence: target.request_fence.clone(),
            protocol: if state.relay_sources.get(target.stable_namespace()) == Some(&target.request_fence) {
                ClientProtocol::Relay
            } else { ClientProtocol::Legacy },
        })
    }

    fn check_bindings(&self, state: &CacheBindings) -> Result<(), &'static str> {
        let protocol = if state.relay_sources.get(&self.stable_namespace) == Some(&self.request_fence) {
            ClientProtocol::Relay
        } else { ClientProtocol::Legacy };
        if state.disabled || state.epoch != self.epoch || protocol != self.protocol {
            return Err("remote.request_context_changed");
        }
        Ok(())
    }

    pub(crate) fn check_current(&self, app: &AppHandle, target: &VerifiedPdiTarget) -> Result<(), &'static str> {
        if self.stable_namespace != target.stable_namespace || self.request_fence != target.request_fence {
            return Err("remote.request_context_changed");
        }
        let runtime = app.state::<DesktopInterconnectState>();
        let state = runtime.pdi_client.bindings.lock().map_err(|_| "remote.session_cache_unavailable")?;
        self.check_bindings(&state)
    }
}

pub(crate) fn capture_source_selection(
    app: &AppHandle, scope: &AuthenticatedInterconnectScope, target: &VerifiedPdiTarget,
) -> Result<PdiSourceSelection, &'static str> {
    check_target(app, scope, target)?;
    let runtime = app.state::<DesktopInterconnectState>();
    let identity = app.state::<DesktopIdentityState>();
    identity.with_current_interconnect_scope(scope, |_| {
        let state = runtime.pdi_client.bindings.lock().map_err(|_| "remote.session_cache_unavailable")?;
        PdiSourceSelection::capture(&state, target)
    })
}

/// A separate namespace of the original session cache, not a second identity
/// or conversation owner. Legacy3 sessions never enter this instance.
#[derive(Default)]
pub(super) struct PdiClientState {
    sessions: ClientSessionState,
    bindings: Mutex<CacheBindings>,
}

impl PdiClientState {
    fn protocol(&self, target: &VerifiedPdiTarget) -> Result<ClientProtocol, &'static str> {
        let state = self.bindings.lock().map_err(|_| "remote.session_cache_unavailable")?;
        if state.disabled {
            return Err("remote.session_cache_unavailable");
        }
        Ok(if state.relay_sources.get(target.stable_namespace())
            == Some(&target.request_fence) {
            ClientProtocol::Relay
        } else {
            ClientProtocol::Legacy
        })
    }

    fn epoch(&self) -> Result<u64, &'static str> {
        let state = self
            .bindings
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        if state.disabled {
            return Err("remote.session_cache_unavailable");
        }
        Ok(state.epoch)
    }

    fn cached(
        &self,
        target: &VerifiedPdiTarget,
        now: u64,
    ) -> Result<Option<RemoteAuthenticatedSession>, &'static str> {
        self.cached_for(target, now, self.protocol(target)?)
    }

    fn cached_for(
        &self,
        target: &VerifiedPdiTarget,
        now: u64,
        protocol: ClientProtocol,
    ) -> Result<Option<RemoteAuthenticatedSession>, &'static str> {
        let mut state = self
            .bindings
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        if state.disabled {
            return Err("remote.session_cache_unavailable");
        }
        let instant = Instant::now();
        state
            .entries
            .retain(|_, entry| instant < entry.idle_deadline || instant < entry.online_deadline);
        let key = remote_session_key(
            target.workspace_id(),
            &target.scope.native.owner_person_id,
            &target.scope.native.device_id,
        );
        let Some(binding) = state.entries.get(&key).filter(|entry| {
            entry.request_fence == target.request_fence
                && entry.protocol == protocol
                && instant < entry.idle_deadline
                && instant < entry.absolute_deadline
        }) else {
            return Ok(None);
        };
        Ok(self
            .sessions
            .cached(
                target.workspace_id(),
                &target.scope.native.owner_person_id,
                &target.scope.native.device_id,
                &target.descriptor.claims.tls_certificate_sha256,
                now,
            )?
            .filter(|session| session.session_id == binding.session_id))
    }

    fn online_renewal_due(
        &self,
        target: &VerifiedPdiTarget,
        now: Instant,
    ) -> Result<bool, &'static str> {
        let state = self
            .bindings
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        if state.disabled {
            return Err("remote.session_cache_unavailable");
        }
        let key = remote_session_key(
            target.workspace_id(),
            &target.scope.native.owner_person_id,
            &target.scope.native.device_id,
        );
        Ok(state
            .entries
            .get(&key)
            .filter(|entry| entry.request_fence == target.request_fence)
            .is_none_or(|entry| {
                entry.online_deadline.saturating_duration_since(now) <= ONLINE_RENEWAL_MARGIN
            }))
    }

    #[cfg(test)]
    fn remember(
        &self,
        target: &VerifiedPdiTarget,
        result: &PdiClientAuthenticationResult,
        epoch: u64,
        now: u64,
    ) -> Result<(), &'static str> {
        self.remember_at(target, result, epoch, now, None)
    }

    fn remember_at(
        &self,
        target: &VerifiedPdiTarget,
        result: &PdiClientAuthenticationResult,
        epoch: u64,
        now: u64,
        endpoint: Option<SocketAddr>,
    ) -> Result<(), &'static str> {
        let protocol = self.protocol(target)?;
        validate_authentication_for(target, result, now, protocol)?;
        let mut state = self
            .bindings
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        if state.disabled || state.epoch != epoch {
            return Err("remote.request_context_changed");
        }
        let instant = Instant::now();
        let remaining =
            |until: u64, limit: u64| Duration::from_millis(until.saturating_sub(now).min(limit));
        let absolute_deadline = instant
            + remaining(
                result.session.expires_at_unix_ms,
                PDI_CLIENT_SESSION_ABSOLUTE_MS,
            );
        let idle_deadline = (instant
            + remaining(
                result.session.idle_expires_at_unix_ms,
                PDI_CLIENT_SESSION_IDLE_MS,
            ))
        .min(absolute_deadline);
        let online_until = result
            .session
            .created_at_unix_ms
            .checked_add(result.accepted_online_ttl_ms)
            .ok_or("remote.authentication_binding_invalid")?;
        let binding = SessionBinding {
            workspace_id: target.workspace_id().to_owned(),
            request_fence: target.request_fence.clone(),
            protocol,
            session_id: result.session.session_id.clone(),
            idle_deadline,
            absolute_deadline,
            online_deadline: instant + remaining(online_until, result.accepted_online_ttl_ms),
            handshake_sequence: result.handshake_sequence,
            endpoint,
        };
        self.sessions.remember_temporary(
            &target.descriptor.claims.tls_certificate_sha256,
            result.session.clone(),
            now,
        )?;
        state
            .entries
            .retain(|_, entry| instant < entry.idle_deadline || instant < entry.online_deadline);
        let key = remote_session_key(
            target.workspace_id(),
            &target.scope.native.owner_person_id,
            &target.scope.native.device_id,
        );
        state.entries.insert(key, binding);
        while state.entries.len() > MAX_BINDINGS {
            let oldest = state
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.idle_deadline)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                state.entries.remove(&oldest);
            } else {
                break;
            }
        }
        Ok(())
    }

    fn authenticated_endpoint(
        &self, target: &VerifiedPdiTarget, session: &RemoteAuthenticatedSession,
        now: u64,
    ) -> Result<SocketAddr, &'static str> {
        if self.cached_for(target, now, ClientProtocol::Relay)?
            .is_none_or(|current| current.session_id != session.session_id) {
            return Err("remote.request_context_changed");
        }
        let state = self.bindings.lock().map_err(|_| "remote.session_cache_unavailable")?;
        let key = remote_session_key(target.workspace_id(), &target.scope.native.owner_person_id,
            &target.scope.native.device_id);
        state.entries.get(&key).filter(|entry| !state.disabled
            && state.relay_sources.get(target.stable_namespace()) == Some(&target.request_fence)
            && entry.request_fence == target.request_fence
            && entry.protocol == ClientProtocol::Relay
            && entry.session_id == session.session_id)
            .and_then(|entry| entry.endpoint).ok_or("remote.request_context_changed")
    }

    fn success(
        &self,
        target: &VerifiedPdiTarget,
        session: &RemoteAuthenticatedSession,
        now: u64,
    ) -> Result<(), &'static str> {
        let mut state = self
            .bindings
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        let key = remote_session_key(
            target.workspace_id(),
            &target.scope.native.owner_person_id,
            &target.scope.native.device_id,
        );
        if let Some(binding) = state.entries.get_mut(&key)
            && binding.request_fence == target.request_fence
            && binding.session_id == session.session_id
        {
            self.sessions.mark_success(session, now)?;
            binding.idle_deadline = (Instant::now()
                + Duration::from_millis(PDI_CLIENT_SESSION_IDLE_MS))
            .min(binding.absolute_deadline);
        }
        Ok(())
    }

    fn invalidate(
        &self,
        target: &VerifiedPdiTarget,
        session: &RemoteAuthenticatedSession,
    ) -> Result<(), &'static str> {
        let mut state = self
            .bindings
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        if self.sessions.invalidate_if_current(session)? {
            let key = remote_session_key(
                target.workspace_id(),
                &target.scope.native.owner_person_id,
                &target.scope.native.device_id,
            );
            state.entries.remove(&key);
        }
        Ok(())
    }

    pub(super) fn disconnect(&self, workspace_id: &str) -> Result<(), &'static str> {
        let mut state = self
            .bindings
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        Self::advance_epoch(&mut state)?;
        self.sessions.disconnect(workspace_id)?;
        state
            .entries
            .retain(|_, entry| entry.workspace_id != workspace_id);
        Ok(())
    }

    pub(super) fn clear(&self) -> Result<(), &'static str> {
        let mut state = self
            .bindings
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        let advanced = Self::advance_epoch(&mut state);
        state.entries.clear();
        state.relay_sources.clear();
        self.sessions.clear()?;
        advanced
    }

    fn advance_epoch(state: &mut CacheBindings) -> Result<(), &'static str> {
        match state.epoch.checked_add(1) {
            Some(next) if !state.disabled => {
                state.epoch = next;
                Ok(())
            }
            _ => {
                state.disabled = true;
                Err("remote.session_cache_unavailable")
            }
        }
    }
}

fn client_material(
    identity: &DesktopIdentityState,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
    now: u64,
    protocol: ClientProtocol,
) -> Result<(RemoteHandshakeHello, PdiClientPresentation), &'static str> {
    identity.with_current_interconnect_material(scope, |root, device, profile| {
        let hello = RemoteHandshakeHello {
            protocol_support: REMOTE_PROTOCOL_SUPPORT,
            trace: ipc::fresh_trace()?,
            handshake_id: ipc::random_hex(16)?,
            target_workspace_id: target.workspace_id().to_owned(),
            person_id: root.identity().person_id().as_str().to_owned(),
            device_id: device.license().device_id().as_str().to_owned(),
            intent: RemoteHandshakeIntent::TrustedDeviceAuthentication,
            requested_capabilities: protocol.capabilities()
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
            client_nonce: ipc::random_hex(32)?,
            client_time_unix_ms: now,
        };
        let claims = PdiClientCredentialClaims {
            schema_version: PDI_CLIENT_CREDENTIAL_SCHEMA_VERSION,
            client_version: protocol.version().into(),
            person_id: hello.person_id.clone(),
            device_id: hello.device_id.clone(),
            device_public_key: hex(device.license().device_public_key().as_bytes()),
            source_workspace_id: profile.personal_workspace_id().to_owned(),
            target_device_id: Some(target.owner_device_id().to_owned()),
            target_workspace_id: Some(target.workspace_id().to_owned()),
            handshake_id: Some(hello.handshake_id.clone()),
            client_nonce: Some(hello.client_nonce.clone()),
            issued_at_unix_ms: now,
            expires_at_unix_ms: now
                .checked_add(PDI_CLIENT_CREDENTIAL_LIFETIME_MS)
                .ok_or("remote.hello_invalid")?,
        };
        let domain = SignatureDomain::new(PDI_CLIENT_CREDENTIAL_DOMAIN)
            .map_err(|_| "remote.hello_invalid")?;
        let signature = device.sign_device(
            &domain,
            &serde_json::to_vec(&claims).map_err(|_| "remote.hello_invalid")?,
        );
        let credential = PdiClientPresentation {
            kind: PdiClientPresentationKind::ClientOnly,
            client_version: protocol.version().into(),
            person_id: claims.person_id.clone(),
            device_id: claims.device_id.clone(),
            source_workspace_id: claims.source_workspace_id.clone(),
            identity_public_key: hex(root.identity().identity_public_key().as_bytes()),
            device_public_key: claims.device_public_key.clone(),
            device_license_base64: Base64UrlUnpadded::encode_string(
                &device
                    .license()
                    .to_bytes()
                    .map_err(|_| "interconnect.device_license_invalid")?,
            ),
            client_credential: PdiClientCredential {
                claims,
                device_signature: hex(signature.as_bytes()),
            },
        };
        yichen_contracts::validate_pdi_client_begin(
            &hello,
            &credential,
            PDI_CLIENT_MAX_ONLINE_TTL_MS,
        )
        .map_err(|_| "remote.hello_invalid")?;
        Ok((hello, credential))
    })
}

fn validate_challenge(
    target: &VerifiedPdiTarget,
    hello: &RemoteHandshakeHello,
    challenge: &yichen_contracts::RemoteHandshakeChallenge,
    now: u64,
) -> Result<(), &'static str> {
    challenge
        .validate()
        .map_err(|_| "remote.authentication_binding_invalid")?;
    if challenge.protocol_version != REMOTE_PROTOCOL_CURRENT_VERSION
        || challenge.trace != hello.trace
        || challenge.handshake_id != hello.handshake_id
        || challenge.workspace_id != target.workspace_id()
        || challenge.server_id != target.owner_device_id()
        || challenge.expires_at_unix_ms <= now
        || challenge.issued_at_unix_ms > now.saturating_add(PDI_CLIENT_CLOCK_SKEW_MS)
        || challenge
            .expires_at_unix_ms
            .saturating_sub(challenge.issued_at_unix_ms)
            > PDI_CLIENT_CLOCK_SKEW_MS
    {
        return Err("remote.authentication_binding_invalid");
    }
    Ok(())
}

fn validate_authentication(
    target: &VerifiedPdiTarget,
    result: &PdiClientAuthenticationResult,
    now: u64,
) -> Result<(), &'static str> {
    validate_authentication_for(target, result, now, ClientProtocol::Legacy)
}

fn validate_authentication_for(
    target: &VerifiedPdiTarget,
    result: &PdiClientAuthenticationResult,
    now: u64,
    protocol: ClientProtocol,
) -> Result<(), &'static str> {
    result
        .validate_for_version(protocol.version())
        .map_err(|_| "remote.authentication_binding_invalid")?;
    let session = &result.session;
    if result.source_device_id != target.owner_device_id()
        || result.source_workspace_id != target.workspace_id()
        || session.person_id != target.scope.native.owner_person_id
        || session.device_id != target.scope.native.device_id
        || session.workspace_id != target.workspace_id()
        || session.created_at_unix_ms > now.saturating_add(PDI_CLIENT_CLOCK_SKEW_MS)
        || session.idle_expires_at_unix_ms <= now
        || session.expires_at_unix_ms <= now
        || result.accepted_online_ttl_ms > PDI_CLIENT_MAX_ONLINE_TTL_MS
    {
        return Err("remote.authentication_binding_invalid");
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthenticationPurpose {
    Request,
    OnlineRenewal,
}

fn require_personal_connection_intent(
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    workspace_id: &str,
) -> Result<(), &'static str> {
    if runtime
        .connected_personal_workspaces(scope)?
        .iter()
        .any(|workspace| workspace == workspace_id)
    {
        Ok(())
    } else {
        Err("remote.request_context_changed")
    }
}

fn check_authentication_context(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
    purpose: AuthenticationPurpose,
) -> Result<(), &'static str> {
    check_target(app, scope, target)?;
    if purpose == AuthenticationPurpose::OnlineRenewal {
        require_personal_connection_intent(
            &app.state::<DesktopInterconnectState>(),
            scope,
            target.workspace_id(),
        )?;
    }
    Ok(())
}

fn authenticate(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
    deadline: Instant,
    protocol: ClientProtocol,
) -> Result<RemoteAuthenticatedSession, &'static str> {
    authenticate_for(app, scope, target, deadline, AuthenticationPurpose::Request, protocol)?
        .ok_or("remote.session_cache_unavailable")
}

fn authenticate_for(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
    deadline: Instant,
    purpose: AuthenticationPurpose,
    protocol: ClientProtocol,
) -> Result<Option<RemoteAuthenticatedSession>, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let runtime = app.state::<DesktopInterconnectState>();
    let gate = runtime.pdi_client.sessions.authentication_gate(
        target.request_fence(),
        &scope.native.owner_person_id,
        &scope.native.device_id,
    )?;
    let _authentication = loop {
        match gate.try_lock() {
            Ok(guard) => break guard,
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err("remote.session_cache_unavailable");
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                identity.check_interconnect_scope(scope)?;
                if purpose == AuthenticationPurpose::OnlineRenewal {
                    require_personal_connection_intent(&runtime, scope, target.workspace_id())?;
                }
                if runtime.keepalive_stopped.load(Ordering::Acquire) {
                    return Err("interconnect.runtime_stopped");
                }
                if Instant::now() >= deadline {
                    return Err("remote.control_busy");
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    };
    check_authentication_context(app, scope, target, purpose)?;
    if runtime.pdi_client.protocol(target)? != protocol {
        return Err("remote.request_context_changed");
    }
    if purpose == AuthenticationPurpose::OnlineRenewal {
        // A concurrent real handshake may already have renewed the proof.
        if !runtime
            .pdi_client
            .online_renewal_due(target, Instant::now())?
        {
            return Ok(None);
        }
    } else if let Some(session) = runtime.pdi_client.cached_for(target, ipc::unix_time_ms()?, protocol)? {
        return Ok(Some(session));
    }
    let epoch = runtime.pdi_client.epoch()?;
    let now = ipc::unix_time_ms()?;
    let (hello, credential) = client_material(&identity, scope, target, now, protocol)?;
    let pinned = pinned_personal_workspace_descriptor(&target.descriptor)?;
    let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
        .map_err(|_| "remote.client_configuration_failed")?;
    let mut connection = target_locator::connect_before(&client, &target.locator, deadline)?;
    let authenticated_endpoint = connection.peer_addr();
    connection.set_cancellation_signal(runtime.keepalive_stopped.clone());
    connection.set_request_deadline(Some(deadline));
    check_authentication_context(app, scope, target, purpose)?;
    let response = exchange_raw(
        &mut connection,
        RemoteWireRequest::PdiClientBegin {
            client_version: protocol.version().into(),
            hello: Box::new(hello.clone()),
            credential: Box::new(credential.clone()),
            desired_online_ttl_ms: PDI_CLIENT_MAX_ONLINE_TTL_MS,
        },
    )?;
    let challenge = match response {
        RemoteWireResponse::PdiClientChallenge {
            client_version,
            capabilities,
            challenge,
        } if client_version == protocol.version() => {
            yichen_contracts::validate_pdi_client_capabilities_for_version(protocol.version(), &capabilities)
                .map_err(|_| "workspace.incompatible")?;
            challenge
        }
        RemoteWireResponse::Failure { error } => return Err(remote_code(&error.code)),
        _ => return Err("workspace.incompatible"),
    };
    validate_challenge(target, &hello, &challenge, ipc::unix_time_ms()?)?;
    let proof = identity.with_current_interconnect_material(scope, |_, device, _| {
        create_device_challenge_proof(&hello, &challenge, device, ipc::unix_time_ms()?)
            .map_err(|_| "remote.authentication_rejected")
    })?;
    let completion = PdiClientCompletion {
        hello,
        challenge: *challenge,
        proof,
        credential,
        desired_online_ttl_ms: PDI_CLIENT_MAX_ONLINE_TTL_MS,
    };
    completion
        .validate()
        .map_err(|_| "remote.authentication_binding_invalid")?;
    check_authentication_context(app, scope, target, purpose)?;
    let response = exchange_raw(
        &mut connection,
        RemoteWireRequest::PdiClientComplete {
            client_version: protocol.version().into(),
            completion: Box::new(completion),
        },
    )?;
    let _ = connection.shutdown();
    let result = match response {
        RemoteWireResponse::PdiClientAuthenticated {
            client_version,
            result,
        } if client_version == protocol.version() => result,
        RemoteWireResponse::PersonalDeviceApprovalPending { pending }
            if pending.workspace_id == target.workspace_id() =>
        {
            return Err("personal.device_approval_required");
        }
        RemoteWireResponse::Failure { error } => return Err(remote_code(&error.code)),
        _ => return Err("workspace.incompatible"),
    };
    let now = ipc::unix_time_ms()?;
    validate_authentication_for(target, &result, now, protocol)?;
    check_authentication_context(app, scope, target, purpose)?;
    identity.with_current_interconnect_scope(scope, |_| {
        if runtime.pdi_client.protocol(target)? != protocol {
            return Err("remote.request_context_changed");
        }
        if purpose == AuthenticationPurpose::OnlineRenewal {
            require_personal_connection_intent(&runtime, scope, target.workspace_id())?;
        }
        runtime.pdi_client.remember_at(target, &result, epoch, now, Some(authenticated_endpoint))
    })?;
    Ok(Some(result.session.clone()))
}

/// Only the original native connection worker calls this. Its v3 contact
/// observation is independent of the longer authentication presence lease.
pub(crate) fn renew_online_if_due(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    workspace_id: &str,
) -> Result<bool, &'static str> {
    let runtime = app.state::<DesktopInterconnectState>();
    let _work = runtime.register_owned_source_work()?;
    if !runtime
        .connected_personal_workspaces(scope)?
        .iter()
        .any(|workspace| workspace == workspace_id)
    {
        return Ok(false);
    }
    let target = capture_verified_target(app, scope, workspace_id)?;
    let protocol = runtime.pdi_client.protocol(&target)?;
    let renewed = if runtime.pdi_client.online_renewal_due(&target, Instant::now())? {
        authenticate_for(
            app, scope, &target, Instant::now() + REQUEST_TIMEOUT,
            AuthenticationPurpose::OnlineRenewal, protocol,
        )?.is_some()
    } else {
        false
    };
    check_authentication_context(app, scope, &target, AuthenticationPurpose::OnlineRenewal)?;
    if protocol == ClientProtocol::Relay {
        let value = invoke_remote_for(app, scope, &target,
            yichen_interconnect::client::KEEPALIVE_OPERATION,
            serde_json::json!({}), RemoteRequestEffect::ReadOnly, protocol)
            .map_err(|(code, _)| code)?;
        let ack: yichen_contracts::PdiConnectionKeepaliveAckV1 =
            serde_json::from_value(value).map_err(|_| "remote.response_invalid")?;
        ack.validate_source_binding(&target.host_source_ref(), &target.receiver_source_ref())
            .map_err(|_| "remote.response_invalid")?;
        check_authentication_context(app, scope, &target, AuthenticationPurpose::OnlineRenewal)?;
    }
    Ok(renewed)
}

fn mutation_operation(operation: &str) -> Result<bool, &'static str> {
    match operation {
        "pdi.session_list" | "pdi.directory" | "pdi.history" | "pdi.profile" | "pdi.receipt" | "pdi.pull" | "pdi.live_poll"
        | "pdi.relay_scopes" | "pdi.roster" | "workspace.connection.keepalive"
        | "pdi.ai_receipt" | "pdi.event_source" | "pdi.participants" | "pdi.groups"
        | "pdi.group_members" | "pdi.group_receipt" | "pdi.content_capabilities" | "pdi.content_history_v1" | "pdi.content_receipt_v1"
        | "pdi.presentation_capabilities_v1" | "pdi.presentation_history_v1"
        | "pdi.file_capabilities_v1" | "pdi.file_prepare_v1" | "pdi.file_receipt_v1" | "pdi.file_metadata_v1"
        | "pdi.content_event_source_v1" => Ok(false),
        "pdi.session_create" | "pdi.session_rename" | "pdi.session_close" | "pdi.publish"
        | "pdi.profile_publish"
        | "pdi.ack"
        | "pdi.ai_publish"
        | "pdi.content_ai_publish_v1"
        | "pdi.content_publish_v1"
        | "pdi.file_publish_v1"
        | "pdi.start_accepting"
        | "pdi.stop_accepting"
        | "pdi.group_create"
        | "pdi.group_dissolve" => Ok(true),
        _ => Err("remote.unsupported_operation"),
    }
}

fn request(
    target: &VerifiedPdiTarget,
    session: &RemoteAuthenticatedSession,
    operation: &str,
    payload: Value,
    effect: RemoteRequestEffect,
) -> Result<RemoteRequestEnvelope<Value>, &'static str> {
    let mutation = mutation_operation(operation)?;
    if mutation != (effect == RemoteRequestEffect::Mutation) {
        return Err("workspace.invalid_request");
    }
    if operation=="pdi.live_poll" {
        let args:pdi::LivePoll=serde_json::from_value(payload.clone()).map_err(|_|"workspace.invalid_request")?;
        args.validate()?;
    }
    if operation == "pdi.publish" || operation=="pdi.content_publish_v1" || operation=="pdi.file_publish_v1" {
        let publish: yichen_server::PersonalConversationPublish =
            serde_json::from_value(if operation=="pdi.publish"{payload.clone()}else{payload.get("request").cloned().ok_or("workspace.invalid_request")?})
                .map_err(|_| "workspace.invalid_request")?;
        if publish.author.actor_kind != yichen_server::PersonalConversationActorKind::Human
            || publish.author.actor_id != target.scope.native.native_principal_id
            || publish.author.source_device_id != target.scope.native.device_id
            || publish.author.source_workspace_id != target.scope.native.personal_workspace_id
        {
            return Err("conversation.personal.binding_invalid");
        }
    }
    let idempotency = if mutation {
        let stable = match operation {
            "pdi.session_create" | "pdi.session_rename" | "pdi.session_close" | "pdi.publish" | "pdi.group_create" | "pdi.group_dissolve" => payload
                .get("mutation_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            "pdi.content_publish_v1"=>payload.get("request").and_then(|request|request.get("mutation_id")).and_then(Value::as_str).map(str::to_owned),
            "pdi.file_publish_v1"=>payload.get("request").and_then(|request|request.get("mutation_id")).and_then(Value::as_str).map(str::to_owned),
            "pdi.ai_publish" | "pdi.content_ai_publish_v1" => payload
                .get("publication_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            "pdi.profile_publish" => payload
                .get("revision")
                .and_then(Value::as_str)
                .map(|revision| format!("profile:{}:{revision}", target.scope.native.device_id)),
            _ => Some(
                serde_json::to_string(&pdi::canonical(&payload))
                    .map_err(|_| "workspace.invalid_request")?,
            ),
        }
        .filter(|stable| !stable.is_empty())
        .ok_or("workspace.invalid_request")?;
        Some(
            IdempotencyContext::new(
                hex(&Sha256::digest(stable.as_bytes()))[..32].to_owned(),
                pdi::canonical_digest(&payload)?,
                operation,
            )
            .map_err(|_| "remote.idempotency_invalid")?,
        )
    } else {
        None
    };
    let request = RemoteRequestEnvelope {
        protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
        trace: ipc::fresh_trace()?,
        request_id: ipc::random_hex(16)?,
        workspace_id: target.workspace_id().to_owned(),
        scope: RemoteRequestScope::Session {
            session_id: session.session_id.clone(),
        },
        operation: operation.to_owned(),
        effect,
        client_time_unix_ms: ipc::unix_time_ms()?,
        payload,
        idempotency,
    };
    pdi::validate_business_request(&request)?;
    request
        .validate_wire_size()
        .map_err(|_| "workspace.invalid_request")?;
    Ok(request)
}

fn remote_code(code: &str) -> &'static str {
    const PDI_CODES: &[&str] = &[
        "workspace.access_denied",
        "workspace.business_unavailable",
        "workspace.source_mismatch",
        "workspace.invalid_request",
        "workspace.idempotency_conflict",
        "workspace.not_found",
        "conversation.session_closed",
        "conversation.session_revision_conflict",
        "conversation.target_offline",
        "workspace.outcome_unknown",
        "workspace.rate_limited",
        "workspace.incompatible",
        "workspace.legacy_settlement_required",
        "remote.session_expired",
        "remote.session_required",
        "remote.authentication_rejected",
        "remote.unsupported_operation",
        "personal.device_approval_required",
        "personal.trust_device_revoked",
        "personal.trust_handshake_superseded",
        "personal.trust_context_changed",
        "personal.trust_source_changed",
        "personal.trust_operation_busy",
        "transfer.invalid_request",
        "transfer.request_not_found",
        "transfer.denied",
        "transfer.revoked",
        "transfer.expired",
        "transfer.invalid_state",
        "transfer.conflict",
        "transfer.integrity",
        "transfer.limited",
        "transfer.effect_uncertain",
        "transfer.source_unavailable",
        "transfer.storage_unavailable",
    ];
    PDI_CODES
        .iter()
        .copied()
        .find(|known| *known == code)
        .unwrap_or_else(|| map_remote_failure(code))
}

fn session_response(
    target: &VerifiedPdiTarget,
    request: &RemoteRequestEnvelope<Value>,
    response: RemoteWireResponse,
) -> Result<Value, Failure> {
    session_response_for(target, request, response, ClientProtocol::Legacy)
}

fn session_response_for(
    target: &VerifiedPdiTarget,
    request: &RemoteRequestEnvelope<Value>,
    response: RemoteWireResponse,
    protocol: ClientProtocol,
) -> Result<Value, Failure> {
    session_response_with_origin(target, request, response, protocol).map(|(data, _)| data)
}

fn session_response_with_origin(
    target: &VerifiedPdiTarget,
    request: &RemoteRequestEnvelope<Value>,
    response: RemoteWireResponse,
    protocol: ClientProtocol,
) -> Result<(Value, Option<IdempotencyResultOrigin>), Failure> {
    let uncertain = request.effect == RemoteRequestEffect::Mutation;
    let RemoteWireResponse::Session { response } = response else {
        return Err(("remote.response_binding_invalid", uncertain));
    };
    response
        .validate()
        .map_err(|_| ("remote.response_invalid", uncertain))?;
    if response.protocol_version != request.protocol_version
        || response.trace != request.trace
        || response.request_id != request.request_id
    {
        return Err(("remote.response_binding_invalid", uncertain));
    }
    match response.outcome {
        RemoteResponseOutcome::Succeeded { data } => {
            if response
                .idempotency
                .as_ref()
                .map(|value| value.key.as_str())
                != request.idempotency.as_ref().map(|value| value.key.as_str())
            {
                return Err(("remote.response_binding_invalid", uncertain));
            }
            let handled = protocol == ClientProtocol::Relay
                && validate_relay_result(target, request, &data).map_err(|code| (code, uncertain))?;
            if !handled {
                validate_result(target, request, &data).map_err(|code| (code, uncertain))?;
            }
            Ok((data, response.idempotency.map(|value| value.origin)))
        }
        RemoteResponseOutcome::Failed { error } => {
            if error.trace_id != request.trace.trace_id || response.idempotency.is_some() {
                return Err(("remote.response_binding_invalid", uncertain));
            }
            let known_outcome =
                error
                    .safe_params
                    .get("outcome_unknown")
                    .and_then(|value| match value {
                        SafeValue::Boolean(value) => Some(*value),
                        _ => None,
                    });
            if matches!(
                error.code.as_str(),
                "remote.session_expired" | "remote.session_required"
            ) && known_outcome != Some(false)
            {
                return Err(("remote.response_binding_invalid", uncertain));
            }
            Err((
                remote_code(&error.code),
                matches!(error.code.as_str(), "workspace.outcome_unknown" | "transfer.effect_uncertain")
                    || known_outcome.unwrap_or(uncertain),
            ))
        }
    }
}

fn validate_result(
    target: &VerifiedPdiTarget,
    request: &RemoteRequestEnvelope<Value>,
    data: &Value,
) -> Result<(), &'static str> {
    let invalid = || "remote.response_binding_invalid";
    match request.operation.as_str() {
        "pdi.session_list" | "pdi.session_create" | "pdi.session_rename" | "pdi.session_close" => {
            crate::remote_capability_commands::validate_managed_session_result(
                yichen_contracts::ConversationSessionAuthorityV1::Personal,
                target.workspace_id(), &request.operation, &request.payload, data,
            ).map_err(|_| invalid())?;
        }
        "pdi.content_capabilities"=>{
            let capabilities:yichen_contracts::ConversationContentCapabilitiesV1=serde_json::from_value(data.clone()).map_err(|_|invalid())?;
            if capabilities.version!=1||capabilities.capability!=yichen_contracts::CONVERSATION_CONTENT_CAPABILITY
                ||capabilities.max_media_bytes==0||capabilities.max_images==0||capabilities.max_parts==0{return Err(invalid());}
        }
        "pdi.presentation_capabilities_v1" => {
            let capabilities: yichen_server::PersonalConversationPresentationCapabilitiesV1 =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
            if capabilities.version != 1 { return Err(invalid()); }
        }
        "pdi.presentation_history_v1" => {
            let args: pdi::History = serde_json::from_value(request.payload.clone()).map_err(|_| invalid())?;
            let page: yichen_server::PersonalConversationPresentationHistoryV1 =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
            page.validate_for(&args.conversation_id, args.cursor.as_deref(), args.limit).map_err(|_| invalid())?;
        }
        "pdi.content_event_source_v1"=>{
            let source:yichen_contracts::PdiIssuedContentEventSourceV1=serde_json::from_value(data.clone()).map_err(|_|invalid())?;
            source.validate().map_err(|_|invalid())?;
            let requested:yichen_contracts::PdiRelayEventSourceRequestV3=serde_json::from_value(request.payload.clone()).map_err(|_|invalid())?;
            if source.source.delivery!=requested.delivery||source.source.delivery.target_source_ref!=target.receiver_source_ref(){return Err(invalid());}
        }
        "pdi.live_poll" => {
            let args:pdi::LivePoll=serde_json::from_value(request.payload.clone()).map_err(|_|invalid())?;
            args.validate().map_err(|_|invalid())?;
            let fields=data.as_object().ok_or_else(invalid)?;
            if fields.len()!=2 || !fields.contains_key("epoch") || !fields.contains_key("event") {return Err(invalid());}
            let result:yichen_contracts::ConversationLivePollResult=serde_json::from_value(data.clone()).map_err(|_|invalid())?;
            if result.epoch!=args.epoch {return Err(invalid());}
            if let Some(body)=result.event {
                body.validate().map_err(|_|invalid())?;
                if body.channel!=yichen_contracts::BeichenActivityChannel::PersonalFramework
                    || body.workspace_id!=target.workspace_id() || body.conversation_id!=args.conversation_id {return Err(invalid());}
            }
        }
        "pdi.directory" => {
            let _: yichen_server::PersonalConversationDirectory =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
        }
        "pdi.publish" | "pdi.receipt" => {
            let receipt: yichen_server::PersonalConversationReceipt =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
            let requested = request
                .payload
                .get("mutation_id")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            match receipt {
                yichen_server::PersonalConversationReceipt::Published {
                    mutation_id,
                    message,
                } => {
                    if mutation_id != requested || message.mutation_id.as_deref() != Some(requested)
                        || !message.has_valid_reply_target_id()
                    {
                        return Err(invalid());
                    }
                    if request.operation == "pdi.publish" {
                        let sent: yichen_server::PersonalConversationPublish =
                            serde_json::from_value(request.payload.clone())
                                .map_err(|_| invalid())?;
                        if !sent.matches_message(&message) {
                            return Err(invalid());
                        }
                    }
                }
                yichen_server::PersonalConversationReceipt::NotFound { mutation_id } => {
                    if mutation_id != requested || request.operation == "pdi.publish" {
                        return Err(invalid());
                    }
                }
            }
        }
        "pdi.history" => {
            let page: yichen_server::PersonalConversationHistory =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
            if page.messages.iter().any(|message| {
                message.reply_to_message_id.is_some() || Some(message.conversation_id.as_str())
                    != request
                        .payload
                        .get("conversation_id")
                        .and_then(Value::as_str)
            }) {
                return Err(invalid());
            }
        }
        "pdi.profile" => {
            let profile: yichen_server::PersonalConversationProfile =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
            for (field, actual) in [
                ("actor_id", profile.actor_id.as_str()),
                ("source_device_id", profile.source_device_id.as_str()),
                ("source_workspace_id", profile.source_workspace_id.as_str()),
            ] {
                if request.payload.get(field).and_then(Value::as_str) != Some(actual) {
                    return Err(invalid());
                }
            }
            if profile.not_modified == Some(true)
                && request.payload.get("revision").and_then(Value::as_str)
                    != Some(profile.revision.as_str())
            {
                return Err(invalid());
            }
        }
        "pdi.profile_publish" => {
            let registered: yichen_server::PersonalConversationProfileRegistered =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
            if !registered.registered
                || registered.source_device_id != target.scope.native.device_id
                || registered.source_workspace_id != target.scope.native.personal_workspace_id
                || request.payload.get("revision").and_then(Value::as_str)
                    != Some(registered.revision.as_str())
            {
                return Err(invalid());
            }
        }
        "pdi.group_create" | "pdi.group_dissolve" | "pdi.group_receipt" => {
            let receipt: yichen_server::PersonalConversationGroupReceipt =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
            let requested = request
                .payload
                .get("mutation_id")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            match receipt {
                yichen_server::PersonalConversationGroupReceipt::Created { mutation_id, group } => {
                    if mutation_id != requested
                        || request.operation == "pdi.group_dissolve"
                        || group.creator.actor_kind
                            != yichen_server::PersonalConversationActorKind::Human
                        || group.creator.actor_id != target.scope.native.native_principal_id
                        || group.creator.source_device_id != target.scope.native.device_id
                        || group.creator.source_workspace_id
                            != target.scope.native.personal_workspace_id
                        || (request.operation == "pdi.group_create"
                            && request.payload.get("display_name").and_then(Value::as_str)
                                != Some(group.display_name.as_str()))
                    {
                        return Err(invalid());
                    }
                }
                yichen_server::PersonalConversationGroupReceipt::Dissolved {
                    mutation_id,
                    conversation_id,
                    ..
                } => {
                    if mutation_id != requested
                        || request.operation == "pdi.group_create"
                        || (request.operation == "pdi.group_dissolve"
                            && request
                                .payload
                                .get("conversation_id")
                                .and_then(Value::as_str)
                                != Some(conversation_id.as_str()))
                    {
                        return Err(invalid());
                    }
                }
                yichen_server::PersonalConversationGroupReceipt::NotFound { mutation_id } => {
                    if mutation_id != requested || request.operation != "pdi.group_receipt" {
                        return Err(invalid());
                    }
                }
            }
        }
        "pdi.group_members" => {
            let page: yichen_server::PersonalConversationGroupMembersPage =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
            if Some(page.conversation_id.as_str())
                != request
                    .payload
                    .get("conversation_id")
                    .and_then(Value::as_str)
            {
                return Err(invalid());
            }
        }
        "pdi.groups" => {
            let _: yichen_server::PersonalConversationGroupsPage =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
        }
        "pdi.participants" => {
            let _: yichen_server::PersonalConversationParticipantsPage =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
        }
        "pdi.ai_publish" | "pdi.ai_receipt" => {
            let receipt: yichen_server::PersonalConversationAiReceipt =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
            let requested = request
                .payload
                .get("publication_id")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            match receipt {
                yichen_server::PersonalConversationAiReceipt::Published { receipt } => {
                    if receipt.publication_id != requested
                        || receipt.source_device_id != target.owner_device_id()
                        || receipt.source_workspace_id != target.workspace_id()
                    {
                        return Err(invalid());
                    }
                    if request.operation == "pdi.ai_publish"
                        && [
                            ("event_id", receipt.event_id.as_str()),
                            ("conversation_id", receipt.conversation_id.as_str()),
                            ("output_sha256", receipt.output_sha256.as_str()),
                        ]
                        .iter()
                        .any(|(field, actual)| {
                            request.payload.get(field).and_then(Value::as_str) != Some(*actual)
                        })
                    {
                        return Err(invalid());
                    }
                }
                yichen_server::PersonalConversationAiReceipt::NotFound { publication_id } => {
                    if publication_id != requested || request.operation == "pdi.ai_publish" {
                        return Err(invalid());
                    }
                }
            }
        }
        "pdi.event_source" => {
            let source: yichen_server::PersonalConversationIssuedEventSource =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
            if request.payload.get("event_id").and_then(Value::as_str)
                != Some(source.event.event_id.as_str())
                || source.person_id != target.owner_person_id()
                || source.source_workspace_id.is_empty()
                || crate::auth::native_device_principal_id(&source.person_id, &source.device_id)
                    .is_err()
            {
                return Err(invalid());
            }
        }
        "pdi.pull" => {
            let _: yichen_server::PersonalConversationEvents =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
        }
        "pdi.ack" => {
            let result: yichen_server::PersonalConversationAcknowledged =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
            let requested = request
                .payload
                .get("event_ids")
                .and_then(Value::as_array)
                .ok_or_else(invalid)?;
            if result
                .acknowledged_event_ids
                .iter()
                .any(|id| !requested.iter().any(|value| value.as_str() == Some(id)))
            {
                return Err(invalid());
            }
        }
        "pdi.start_accepting" | "pdi.stop_accepting" => {
            let result: yichen_server::PersonalConversationAccepting =
                serde_json::from_value(data.clone()).map_err(|_| invalid())?;
            if request.payload.get("accepting").and_then(Value::as_bool) != Some(result.accepting) {
                return Err(invalid());
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn invoke_remote(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
    operation: &str,
    arguments: Value,
    effect: RemoteRequestEffect,
) -> Result<Value, Failure> {
    invoke_remote_with_origin(app, scope, target, operation, arguments, effect).map(|(data, _)| data)
}

pub(crate) fn invoke_remote_with_origin(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
    operation: &str,
    arguments: Value,
    effect: RemoteRequestEffect,
) -> Result<(Value, Option<IdempotencyResultOrigin>), Failure> {
    let protocol = app.state::<DesktopInterconnectState>().pdi_client.protocol(target)
        .map_err(|code| (code, false))?;
    invoke_remote_for_with_origin(app, scope, target, operation, arguments, effect, protocol)
}

/// Settlement before activation uses the original version; it never negotiates
/// or replaces an activated relay session with a legacy session.
pub(crate) fn invoke_remote_legacy(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
    operation: &str,
    arguments: Value,
    effect: RemoteRequestEffect,
) -> Result<Value, Failure> {
    invoke_remote_for(app, scope, target, operation, arguments, effect, ClientProtocol::Legacy)
}

pub(crate) fn relay_source_active(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
) -> Result<bool, &'static str> {
    check_target(app, scope, target)?;
    let runtime = app.state::<DesktopInterconnectState>();
    let identity = app.state::<DesktopIdentityState>();
    identity.with_current_interconnect_scope(scope, |_| {
        runtime.pdi_client.protocol(target).map(|protocol| protocol == ClientProtocol::Relay)
    })
}

/// Publish through the exact original relay session. A transfer never silently
/// reauthenticates or replays a mutation after its session/source has changed.
pub(crate) fn publish_selected_remote_appearance(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
) -> Result<Value, Failure> {
    with_remote_appearance_transport(app, scope, target, |capture, exchange, current, _| {
        appearance_binary_client::publish_selected_personal(app, capture, exchange, current)
    })
}

pub(crate) fn fetch_remote_personal_appearance_manifest(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
    source: &yichen_contracts::PdiSoftwareSourceRefV1,
) -> Result<crate::pixel_ai_appearance_cache::PersonalAppearanceManifest, Failure> {
    with_remote_appearance_transport(app, scope, target, |capture, exchange, current, _| {
        appearance_binary_client::fetch_personal_manifest(capture, source, exchange, current)
    })
}

pub(crate) fn download_remote_personal_appearance_asset(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
    manifest: &crate::pixel_ai_appearance_cache::PersonalAppearanceManifest,
    asset_id: &str,
) -> Result<yichen_contracts::PersonalAppearanceTransferBinding, Failure> {
    with_remote_appearance_transport(app, scope, target, |capture, exchange, current, commit_current| {
        appearance_binary_client::download_personal_asset(app, capture, manifest, asset_id,
            exchange, current, commit_current)
    })
}

pub(crate) fn with_remote_appearance_transport<R>(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
    action: impl FnOnce(
        &appearance_binary_client::NativePersonalAppearanceClientCapture,
        &mut dyn FnMut(&RemoteRequestEnvelope<Value>) -> Result<Value, Failure>,
        &(dyn Fn() -> Result<(), &'static str> + Send + Sync),
        &(dyn Fn() -> Result<(), &'static str> + Send + Sync),
    ) -> Result<R, Failure>,
) -> Result<R, Failure> {
    with_remote_binary_transport(app,scope,target,false,action)
}

pub(crate) fn with_remote_conversation_media_transport<R>(app:&AppHandle,scope:&AuthenticatedInterconnectScope,target:&VerifiedPdiTarget,
    action:impl FnOnce(&super::conversation_media_binary_client::NativeConversationMediaClientCapture,
        &mut dyn FnMut(&RemoteRequestEnvelope<Value>)->Result<Value,Failure>,
        &(dyn Fn()->Result<(),&'static str>+Send+Sync))->Result<R,Failure>)->Result<R,Failure>{
    with_remote_binary_transport(app,scope,target,true,|capture,exchange,current,_| {
        let capture=capture.conversation_media_capture().map_err(|code|(code,false))?;
        action(&capture,exchange,current)
    })
}

pub(crate) fn conversation_content_capabilities(app:&AppHandle,scope:&AuthenticatedInterconnectScope,target:&VerifiedPdiTarget)
    ->Result<Option<yichen_contracts::ConversationContentCapabilitiesV1>,Failure>{
    let known=|code|(code,false);
    let session=authenticate(app,scope,target,Instant::now()+REQUEST_TIMEOUT,ClientProtocol::Relay).map_err(known)?;
    let key=super::transfer_host_runtime::operation_digest(&(&scope.epoch,target.stable_namespace(),&session.session_id))
        .map_err(|_|known("transfer.storage_unavailable"))?;
    let state=app.state::<super::transfer_host_runtime::DesktopTransferHostState>();
    if let Some(cached)=state.media_content_capability(&key).map_err(|_|known("transfer.storage_unavailable"))? {return Ok(cached);}
    let value=match invoke_remote(app,scope,target,"pdi.content_capabilities",json!({}),RemoteRequestEffect::ReadOnly){
        Ok(value)=>Some(serde_json::from_value(value).map_err(|_|known("remote.response_binding_invalid"))?),
        Err(("remote.unsupported_operation",false))=>None,
        Err(error)=>return Err(error),
    };
    state.remember_media_content_capability(key,value.clone()).map_err(|_|known("transfer.storage_unavailable"))?;
    Ok(value)
}

pub(crate) fn upload_remote_conversation_content(app:&AppHandle,scope:&AuthenticatedInterconnectScope,target:&VerifiedPdiTarget,
    conversation_scope:yichen_contracts::PdiRelayScopeV1,conversation_id:&str,publication:yichen_contracts::ConversationMediaPublicationV1,
    content:&yichen_contracts::ConversationContentV1,sources:&[super::conversation_media_native::LocalConversationMediaSource])
    ->Result<(),Failure>{
    with_remote_conversation_media_transport(app,scope,target,|capture,exchange,current|{
        let capabilities=conversation_content_capabilities(app,scope,target)?.ok_or(("conversation.media_unsupported",false))?;
        let images=content.parts.iter().filter_map(|part|if let yichen_contracts::ConversationContentPartV1::Attachment {attachment,..}=part{Some(attachment)}else{None}).collect::<Vec<_>>();
        if capabilities.version!=1||capabilities.capability!=yichen_contracts::CONVERSATION_CONTENT_CAPABILITY
            ||content.parts.len()>capabilities.max_parts as usize||images.len()>capabilities.max_images as usize
            ||images.iter().any(|attachment|attachment.media_ref.byte_length>capabilities.max_media_bytes||!capabilities.mime_types.contains(&attachment.media_ref.mime_type)){
            return Err(("conversation.media_unsupported",false));
        }
        current().map_err(|code|(code,false))?;
        if !matches!(&publication,yichen_contracts::ConversationMediaPublicationV1::Human {..}) {
            let key=super::conversation_media_native::ai_content_source_key(target.workspace_id(),conversation_id,&publication).map_err(|code|(code,false))?;
            super::conversation_media_native::archive_content_sources(app,scope,content,sources,&key,ipc::unix_time_ms().map_err(|code|(code,false))?).map_err(|code|(code,false))?;
        }
        let attachments=app.state::<yichen_transfer::ConversationAttachmentStore>();
        for attachment in images {
            current().map_err(|code|(code,false))?;
            let source=sources.iter().find(|source|source.media_ref==attachment.media_ref).ok_or(("beichen.framework_response_invalid",false))?;
            let binding=yichen_contracts::ConversationMediaTransferBindingV1::Upload {binding:yichen_contracts::ConversationMediaUploadBindingV1 {
                version:1,scope:conversation_scope.clone(),conversation_id:conversation_id.into(),publication:publication.clone(),media_ref:attachment.media_ref.clone()}};
            let mut local=super::conversation_media_native::ArchivedConversationMediaSource::new(&attachments,&scope.native.owner_person_id,&source.attachment_id,&binding)
                .map_err(|_|("transfer.source_unavailable",false))?;
            let yichen_contracts::ConversationMediaTransferBindingV1::Upload {binding}=binding else{unreachable!()};
            super::conversation_media_binary_client::upload_personal(app,capture,binding,&mut local,exchange,current)?;
        }
        Ok(())
    })
}

pub(crate) fn upload_remote_conversation_files(app:&AppHandle,scope:&AuthenticatedInterconnectScope,target:&VerifiedPdiTarget,
    conversation:&str,mutation:&str,files:&[yichen_contracts::ConversationFileAttachmentV1])->Result<(),Failure>{
    with_remote_conversation_media_transport(app,scope,target,|capture,exchange,current|{
        for file in files {
            current().map_err(|code|(code,false))?;
            let binding=yichen_contracts::ConversationFileUploadBindingV1 {version:1,
                scope:yichen_contracts::PdiRelayScopeV1::Personal {workspace_id:target.workspace_id().into()},
                conversation_id:conversation.into(),publication:yichen_contracts::ConversationMediaPublicationV1::Human {mutation_id:mutation.into()},
                file_ref:file.file_ref.clone()};
            let transfer=yichen_contracts::ConversationMediaTransferBindingV1::FileUpload {binding:binding.clone()};
            let mut source=super::conversation_files_native::PreparedConversationFileSource::new(app,scope,file,&transfer)
                .map_err(|_|("transfer.source_unavailable",false))?;
            super::conversation_media_binary_client::upload_personal_file(app,capture,binding,&mut source,exchange,current)?;
        }
        Ok(())
    })
}

fn with_remote_binary_transport<R>(
    app:&AppHandle,scope:&AuthenticatedInterconnectScope,target:&VerifiedPdiTarget,media:bool,
    action:impl FnOnce(&appearance_binary_client::NativePersonalAppearanceClientCapture,
        &mut dyn FnMut(&RemoteRequestEnvelope<Value>)->Result<Value,Failure>,
        &(dyn Fn()->Result<(),&'static str>+Send+Sync),&(dyn Fn()->Result<(),&'static str>+Send+Sync))->Result<R,Failure>,
)->Result<R,Failure>{
    let known = |code| (code, false);
    let runtime = app.state::<DesktopInterconnectState>();
    let identity = app.state::<DesktopIdentityState>();
    let _work = runtime.register_owned_source_work().map_err(known)?;
    require_personal_connection_intent(&runtime, scope, target.workspace_id()).map_err(known)?;
    let selection = capture_source_selection(app, scope, target).map_err(known)?;
    if !selection.is_relay() {
        return Err(known("workspace.incompatible"));
    }
    let session = authenticate(app, scope, target, Instant::now() + REQUEST_TIMEOUT,
        ClientProtocol::Relay).map_err(known)?;
    let endpoint = runtime.pdi_client.authenticated_endpoint(target, &session,
        ipc::unix_time_ms().map_err(known)?).map_err(known)?;
    let pinned = pinned_personal_workspace_descriptor(&target.descriptor).map_err(known)?;
    let capture = appearance_binary_client::NativePersonalAppearanceClientCapture::from_native(
        scope.clone(), target.host_source_ref(), session.clone(), endpoint, pinned).map_err(known)?;
    let commit_current = || {
        if runtime.keepalive_stopped.load(Ordering::Acquire) {
            return Err("interconnect.runtime_stopped");
        }
        require_personal_connection_intent(&runtime, scope, target.workspace_id())?;
        selection.check_current(app, target)?;
        if runtime.pdi_client.authenticated_endpoint(target, &session, ipc::unix_time_ms()?)?
            != endpoint {
            return Err("remote.request_context_changed");
        }
        Ok(())
    };
    let current = || {
        identity.check_interconnect_scope(scope)?;
        check_target(app, scope, target)?;
        commit_current()
    };
    let mut exchange = |request: &RemoteRequestEnvelope<Value>| -> Result<Value, Failure> {
        if media {
            if request.operation!="pdi.conversation_media.transfer"{return Err(known("workspace.invalid_request"));}
            let action:yichen_contracts::TransferManagementRequest=serde_json::from_value(request.payload.clone()).map_err(|_|known("transfer.invalid_request"))?;
            let expected=yichen_interconnect::client::personal_conversation_media_transfer_request(target.workspace_id(),&session.session_id,&action,request.client_time_unix_ms).map_err(known)?;
            if expected.effect!=request.effect||expected.idempotency!=request.idempotency{return Err(known("remote.idempotency_binding_invalid"));}
        } else {personal_appearance::validate_request(request).map_err(known)?;}
        request.validate_wire_size().map_err(|_| known("remote.request_too_large"))?;
        if request.workspace_id != target.workspace_id()
            || !matches!(&request.scope, RemoteRequestScope::Session { session_id }
                if session_id == &session.session_id) {
            return Err(known("remote.request_context_changed"));
        }
        current().map_err(known)?;
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        let pinned = pinned_personal_workspace_descriptor(&target.descriptor).map_err(known)?;
        let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
            .map_err(|_| known("remote.client_configuration_failed"))?;
        let mut connection = target_locator::connect_before(&client, &target.locator, deadline)
            .map_err(known)?;
        connection.set_cancellation_signal(runtime.keepalive_stopped.clone());
        connection.set_request_deadline(Some(deadline));
        current().map_err(known)?;
        let uncertain = request.effect == RemoteRequestEffect::Mutation;
        let result = exchange_raw(&mut connection, RemoteWireRequest::Session {
            request: Box::new(request.clone()),
        }).map_err(|code| (code, uncertain))
            .and_then(|response| session_response_for(target, request, response, ClientProtocol::Relay));
        let _ = connection.shutdown();
        if result.is_ok() {
            current().map_err(|code| (code, uncertain))?;
            runtime.pdi_client.success(target, &session,
                ipc::unix_time_ms().map_err(|code| (code, uncertain))?)
                .map_err(|code| (code, uncertain))?;
        }
        result
    };
    action(&capture, &mut exchange, &current, &commit_current)
}

pub(crate) fn activate_v3(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
    evidence: crate::framework_connector::pdi::NativePdiActivationEvidence,
) -> Result<(), &'static str> {
    evidence.check_current(scope, target)?;
    let runtime = app.state::<DesktopInterconnectState>();
    let gate = runtime.pdi_client.sessions.authentication_gate(
        target.request_fence(), &scope.native.owner_person_id, &scope.native.device_id,
    )?;
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let _authentication = loop {
        match gate.try_lock() {
            Ok(guard) => break guard,
            Err(std::sync::TryLockError::Poisoned(_)) => return Err("remote.session_cache_unavailable"),
            Err(std::sync::TryLockError::WouldBlock) => {
                check_target(app, scope, target)?;
                if Instant::now() >= deadline { return Err("remote.control_busy"); }
                thread::sleep(Duration::from_millis(10));
            }
        }
    };
    check_target(app, scope, target)?;
    let identity = app.state::<DesktopIdentityState>();
    identity.with_current_interconnect_scope(scope, |_| {
        evidence.check_current(scope, target)?;
        let mut state = runtime.pdi_client.bindings.lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        if state.disabled { return Err("remote.session_cache_unavailable"); }
        if !state.relay_sources.contains_key(target.stable_namespace())
            && state.relay_sources.len() >= MAX_BINDINGS {
            return Err("remote.control_busy");
        }
        state.relay_sources.insert(target.stable_namespace.clone(), target.request_fence.clone());
        Ok(())
    })
}

/// Only an explicit native receive edge may consume the source owner's
/// no-relay-debt proof. The owner keeps admission paused until it observes this
/// selector change; failure here never unfreezes admission or retries work.
pub(crate) fn reset_remote_legacy_selection(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
    evidence: &crate::framework_connector::pdi::NativePdiLegacyResumeEvidence,
) -> Result<(), &'static str> {
    evidence.check_current(scope, target)?;
    let runtime = app.state::<DesktopInterconnectState>();
    let gate = runtime.pdi_client.sessions.authentication_gate(target.request_fence(),
        &scope.native.owner_person_id, &scope.native.device_id)?;
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let _authentication = loop {
        match gate.try_lock() {
            Ok(guard) => break guard,
            Err(std::sync::TryLockError::Poisoned(_)) => return Err("remote.session_cache_unavailable"),
            Err(std::sync::TryLockError::WouldBlock) => {
                check_target(app, scope, target)?;
                if Instant::now() >= deadline { return Err("remote.control_busy"); }
                thread::sleep(Duration::from_millis(10));
            }
        }
    };
    check_target(app, scope, target)?;
    let identity = app.state::<DesktopIdentityState>();
    identity.with_current_interconnect_scope(scope, |_| {
        evidence.check_current(scope, target)?;
        let mut state = runtime.pdi_client.bindings.lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        PdiClientState::advance_epoch(&mut state)?;
        // This is the PDI authentication cache, not the original user's
        // workspace connection intent or any accepted task/outbox.
        runtime.pdi_client.sessions.disconnect(target.workspace_id())?;
        let key = remote_session_key(target.workspace_id(), &scope.native.owner_person_id,
            &scope.native.device_id);
        state.entries.remove(&key);
        state.relay_sources.remove(target.stable_namespace());
        Ok(())
    })
}

fn invoke_remote_for(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
    operation: &str,
    arguments: Value,
    effect: RemoteRequestEffect,
    protocol: ClientProtocol,
) -> Result<Value, Failure> {
    invoke_remote_for_with_origin(app, scope, target, operation, arguments, effect, protocol).map(|(data, _)| data)
}

fn invoke_remote_for_with_origin(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &VerifiedPdiTarget,
    operation: &str,
    arguments: Value,
    effect: RemoteRequestEffect,
    protocol: ClientProtocol,
) -> Result<(Value, Option<IdempotencyResultOrigin>), Failure> {
    let known = |code| (code, false);
    if mutation_operation(operation).map_err(known)? != (effect == RemoteRequestEffect::Mutation) {
        return Err(known("workspace.invalid_request"));
    }
    if protocol == ClientProtocol::Legacy && matches!(operation,
        "pdi.relay_scopes" | "pdi.roster" | "workspace.connection.keepalive") {
        return Err(known("remote.unsupported_operation"));
    }
    if protocol == ClientProtocol::Relay {
        relay::validate_relay_request(target, operation, &arguments).map_err(known)?;
    }
    let runtime = app.state::<DesktopInterconnectState>();
    if runtime.pdi_client.protocol(target).map_err(known)? != protocol {
        return Err(known("remote.request_context_changed"));
    }
    let _work = runtime.register_owned_source_work().map_err(known)?;
    check_target(app, scope, target).map_err(known)?;
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let mut session = match runtime
        .pdi_client
        .cached_for(target, ipc::unix_time_ms().map_err(known)?, protocol)
        .map_err(known)?
    {
        Some(session) => session,
        None => authenticate(app, scope, target, deadline, protocol).map_err(known)?,
    };
    for attempt in 0..2 {
        let request =
            request(target, &session, operation, arguments.clone(), effect).map_err(known)?;
        let pinned = pinned_personal_workspace_descriptor(&target.descriptor).map_err(known)?;
        let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
            .map_err(|_| known("remote.client_configuration_failed"))?;
        let mut connection =
            target_locator::connect_before(&client, &target.locator, deadline).map_err(known)?;
        connection.set_cancellation_signal(runtime.keepalive_stopped.clone());
        connection.set_request_deadline(Some(deadline));
        check_target(app, scope, target).map_err(known)?;
        if runtime.pdi_client.protocol(target).map_err(known)? != protocol {
            return Err(known("remote.request_context_changed"));
        }
        // From this point even a partial write may have reached admission.
        let result = exchange_raw(
            &mut connection,
            RemoteWireRequest::Session {
                request: Box::new(request.clone()),
            },
        )
        .map_err(|code| (code, effect == RemoteRequestEffect::Mutation))
        .and_then(|response| session_response_with_origin(target, &request, response, protocol));
        let _ = connection.shutdown();
        match result {
            Err(("remote.session_expired" | "remote.session_required", false)) if attempt == 0 => {
                runtime
                    .pdi_client
                    .invalidate(target, &session)
                    .map_err(known)?;
                check_target(app, scope, target).map_err(known)?;
                session = authenticate(app, scope, target, deadline, protocol).map_err(known)?;
            }
            result => {
                if result.is_ok() {
                    check_target(app, scope, target)
                        .map_err(|code| (code, effect == RemoteRequestEffect::Mutation))?;
                    runtime
                        .pdi_client
                        .success(
                            target,
                            &session,
                            ipc::unix_time_ms()
                                .map_err(|code| (code, effect == RemoteRequestEffect::Mutation))?,
                        )
                        .map_err(|code| (code, effect == RemoteRequestEffect::Mutation))?;
                }
                return result;
            }
        }
    }
    Err(known("remote.session_expired"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;
    use yichen_contracts::{PersonalWorkspaceDescriptorClaims, ServerLicenseClaims};

    static SEQUENCE: AtomicU64 = AtomicU64::new(1);

    struct TestTarget {
        root: PathBuf,
        target: VerifiedPdiTarget,
    }
    impl Drop for TestTarget {
        fn drop(&mut self) {
            assert!(
                self.root
                    .starts_with(std::env::temp_dir().canonicalize().unwrap())
            );
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
    impl TestTarget {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "yichen-pdi-client-binding-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&root).unwrap();
            let root = root.canonicalize().unwrap();
            std::fs::create_dir(root.join("identities")).unwrap();
            std::fs::create_dir(root.join("workspaces")).unwrap();
            let person = PersonId::parse("1".repeat(64)).unwrap();
            let profile = yichen_identity::IdentityProfileService::new()
                .open_or_create(&root.join("identities"), &root.join("workspaces"), &person)
                .unwrap();
            let device_id = "2".repeat(32);
            let scope = AuthenticatedInterconnectScope {
                epoch: "3".repeat(32),
                native: crate::auth::AuthenticatedNativeIdentityContext {
                    native_principal_id: crate::auth::native_device_principal_id(
                        person.as_str(),
                        &device_id,
                    )
                    .unwrap(),
                    owner_person_id: person.as_str().to_owned(),
                    device_id,
                    account_name: "fixture".into(),
                    display_name: "Native human".into(),
                    personal_workspace_id: profile.personal_workspace_id().to_owned(),
                },
                profile,
                identity_public_key: "4".repeat(64),
                device_public_key: "5".repeat(64),
            };
            let key = IdentityCrypto::new().generate_signing_key().unwrap();
            let claims = ServerLicenseClaims {
                schema_version: yichen_contracts::SERVER_LICENSE_SCHEMA_VERSION,
                server_id: "a".repeat(32),
                workspace_id: "b".repeat(32),
                display_name: "Hash fixture".into(),
                server_public_key: hex(key.public_key().as_bytes()),
                tls_server_name: format!("{}.yichen.local", "a".repeat(32)),
                tls_certificate_der_base64: "AQ".into(),
                tls_certificate_sha256: "d".repeat(64),
                candidate_addresses: vec!["https://192.168.55.2:28450".into()],
                registration_path: yichen_contracts::SERVER_REGISTRATION_PATH.into(),
                created_at_unix_ms: 1_000,
                expires_at_unix_ms: None,
            };
            let signature = key.sign(
                &SignatureDomain::new("server.license").unwrap(),
                &serde_json::to_vec(&claims).unwrap(),
            );
            let license = ServerLicense {
                claims,
                signature: hex(signature.as_bytes()),
            };
            let locator = WorkspaceConnectionStore::resolve_target_locator(
                &scope,
                &crate::workspace_connections::VerifiedLocatorTarget::from_server_license(&license)
                    .unwrap(),
                None,
            )
            .unwrap();
            // Unit fixtures exercise binding/codec/cache only. Production targets
            // can only be captured through the verified Personal trust path.
            let descriptor = PersonalWorkspaceDescriptor {
                claims: PersonalWorkspaceDescriptorClaims {
                    schema_version: yichen_contracts::PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
                    descriptor_id: "6".repeat(64),
                    person_id: person.as_str().to_owned(),
                    owner_device_id: "a".repeat(32),
                    owner_device_public_key: hex(key.public_key().as_bytes()),
                    workspace_id: "b".repeat(32),
                    display_name: "Source".into(),
                    tls_certificate_der_base64: "AQ".into(),
                    tls_certificate_sha256: "d".repeat(64),
                    candidate_addresses: locator.candidate_addresses.clone(),
                    revision: 1,
                    updated_at_unix_ms: 1_000,
                },
                owner_device_signature: "7".repeat(128),
            };
            let (stable_namespace, request_fence) =
                target_bindings(&scope, &descriptor, &locator).unwrap();
            Self {
                root,
                target: VerifiedPdiTarget {
                    scope,
                    descriptor,
                    locator,
                    stable_namespace,
                    request_fence,
                },
            }
        }
    }

    fn rebind(target: &mut VerifiedPdiTarget) {
        (target.stable_namespace, target.request_fence) =
            target_bindings(&target.scope, &target.descriptor, &target.locator).unwrap();
    }

    fn authentication(target: &VerifiedPdiTarget) -> PdiClientAuthenticationResult {
        let now = ipc::unix_time_ms().unwrap();
        PdiClientAuthenticationResult {
            session: RemoteAuthenticatedSession {
                schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
                session_id: "8".repeat(32),
                kind: RemoteAuthenticatedSessionKind::TrustedDevice,
                server_id: None,
                workspace_id: target.workspace_id().to_owned(),
                person_id: target.scope.native.owner_person_id.clone(),
                device_id: target.scope.native.device_id.clone(),
                member_id: None,
                granted_capabilities: PDI_CLIENT_CAPABILITIES
                    .iter()
                    .map(|value| (*value).to_owned())
                    .collect(),
                policy_generation: 1,
                created_at_unix_ms: now,
                idle_expires_at_unix_ms: now + PDI_CLIENT_SESSION_IDLE_MS,
                expires_at_unix_ms: now + PDI_CLIENT_SESSION_ABSOLUTE_MS,
            },
            source_device_id: target.owner_device_id().to_owned(),
            source_workspace_id: target.workspace_id().to_owned(),
            accepted_online_ttl_ms: PDI_CLIENT_MAX_ONLINE_TTL_MS,
            handshake_sequence: 1,
        }
    }

    fn publish_payload(target: &VerifiedPdiTarget) -> Value {
        json!({"mutation_id":"frozen-mutation", "conversation_id":"conversation", "body":"Frozen body",
            "author":{"actor_id":target.scope.native.native_principal_id, "actor_kind":"human", "display_name":"Frozen name",
            "source_device_id":target.scope.native.device_id, "source_workspace_id":target.scope.native.personal_workspace_id,
            "avatar_data_url":null}})
    }

    fn success(request: &RemoteRequestEnvelope<Value>, data: Value) -> RemoteWireResponse {
        let mut response = successful_remote_response(request, data, ipc::unix_time_ms().unwrap());
        response.idempotency = request.idempotency.as_ref().map(|binding| {
            IdempotencyResult::new(binding.key.clone(), IdempotencyResultOrigin::Executed).unwrap()
        });
        RemoteWireResponse::Session {
            response: Box::new(response),
        }
    }

    #[test]
    fn managed_session_replay_origin_survives_validated_personal_envelope() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let auth = authentication(target);
        let args = json!({"mutation_id":"1".repeat(32),"target":{"kind":"actor","actor_id":"2".repeat(32)},"title":"Personal"});
        let request = request(target, &auth.session, "pdi.session_create", args.clone(), RemoteRequestEffect::Mutation).unwrap();
        let receipt = json!({"mutation_id":args["mutation_id"],"session":{
            "session":{"authority":"personal","source_workspace_id":target.workspace_id(),"conversation_id":"3".repeat(32)},
            "target":args["target"],"title":"Personal","state":"open","revision":1,
            "created_at_unix_ms":10,"updated_at_unix_ms":10,"capabilities":{"send":true,"rename":true,"close":true}
        }});
        let mut replay = success(&request, receipt.clone());
        let RemoteWireResponse::Session { response } = &mut replay else { unreachable!() };
        response.idempotency.as_mut().unwrap().origin = IdempotencyResultOrigin::Reused;
        assert_eq!(session_response_with_origin(target, &request, replay, ClientProtocol::Legacy).unwrap(),
            (receipt, Some(IdempotencyResultOrigin::Reused)));
    }

    fn failure(
        request: &RemoteRequestEnvelope<Value>,
        code: &'static str,
        unknown: Option<bool>,
    ) -> RemoteWireResponse {
        let RemoteWireResponse::Failure { mut error } = failure_response(code) else {
            unreachable!()
        };
        error.trace_id = request.trace.trace_id.clone();
        error.safe_params.clear();
        if let Some(unknown) = unknown {
            error
                .safe_params
                .insert("outcome_unknown".into(), SafeValue::Boolean(unknown));
        }
        RemoteWireResponse::Session {
            response: Box::new(RemoteResponseEnvelope {
                protocol_version: request.protocol_version,
                trace: request.trace.clone(),
                request_id: request.request_id.clone(),
                server_time_unix_ms: ipc::unix_time_ms().unwrap(),
                outcome: RemoteResponseOutcome::Failed { error },
                idempotency: None,
            }),
        }
    }

    #[test]
    fn pdi_client_stable_pending_identity_survives_locator_pin_and_login_epoch_changes() {
        let fixture = TestTarget::new();
        let original = &fixture.target;
        assert_eq!(original.stable_namespace().len(), 64);
        assert_eq!(original.request_fence().len(), 64);
        for change in ["epoch", "locator", "pin"] {
            let mut changed = original.clone();
            match change {
                "epoch" => changed.scope.epoch = "9".repeat(32),
                "locator" => {
                    changed.locator = changed
                        .locator
                        .with_temporary_locator(Some("https://changed.example:28450"))
                        .unwrap()
                }
                "pin" => changed.descriptor.claims.tls_certificate_sha256 = "e".repeat(64),
                _ => unreachable!(),
            }
            rebind(&mut changed);
            assert_eq!(
                changed.stable_namespace(),
                original.stable_namespace(),
                "{change} is not a new pending namespace"
            );
            assert_ne!(
                changed.request_fence(),
                original.request_fence(),
                "{change} retires captured requests"
            );
        }
        for change in [
            "native_device",
            "source_workspace",
            "remote_key",
            "remote_device",
        ] {
            let mut changed = original.clone();
            match change {
                "native_device" => changed.scope.native.device_id = "f".repeat(32),
                "source_workspace" => changed.scope.native.personal_workspace_id = "f".repeat(32),
                "remote_key" => changed.descriptor.claims.owner_device_public_key = "f".repeat(64),
                "remote_device" => changed.descriptor.claims.owner_device_id = "f".repeat(32),
                _ => unreachable!(),
            }
            rebind(&mut changed);
            assert_ne!(
                changed.stable_namespace(),
                original.stable_namespace(),
                "{change} must isolate durable intent"
            );
        }
    }

    #[test]
    fn pdi_client_cache_never_upgrades_legacy_or_renews_online_proof_from_reads() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let runtime = DesktopInterconnectState::default();
        let result = authentication(target);
        let now = result.session.created_at_unix_ms;
        let mut legacy = result.session.clone();
        legacy.granted_capabilities = vec![
            "workspace.admin".into(),
            "workspace.read".into(),
            "workspace.write".into(),
        ];
        runtime
            .client_sessions
            .remember(
                &target.descriptor.claims.tls_certificate_sha256,
                legacy.clone(),
                now,
            )
            .unwrap();
        assert!(runtime.pdi_client.cached(target, now).unwrap().is_none());
        let mut invalid = result.clone();
        invalid.session = legacy.clone();
        assert!(
            runtime
                .pdi_client
                .remember(target, &invalid, 0, now)
                .is_err()
        );
        runtime
            .pdi_client
            .remember(target, &result, 0, now)
            .unwrap();
        assert!(
            runtime
                .pdi_client
                .sessions
                .connected_personal_workspaces(
                    &target.scope.native.owner_person_id,
                    &target.scope.native.device_id,
                )
                .unwrap()
                .is_empty(),
            "PDI authentication is not an explicit receive connection"
        );
        assert_eq!(
            runtime
                .connected_personal_workspaces(&target.scope)
                .unwrap(),
            vec![target.workspace_id().to_owned()]
        );
        let key = remote_session_key(
            target.workspace_id(),
            &target.scope.native.owner_person_id,
            &target.scope.native.device_id,
        );
        let before = runtime.pdi_client.bindings.lock().unwrap().entries[&key].clone();
        runtime
            .pdi_client
            .success(target, &result.session, now + 1)
            .unwrap();
        let after = runtime.pdi_client.bindings.lock().unwrap().entries[&key].clone();
        assert_eq!(before.online_deadline, after.online_deadline);
        assert_eq!(before.handshake_sequence, after.handshake_sequence);
        assert_eq!(before.absolute_deadline, after.absolute_deadline);
        assert_eq!(
            runtime
                .client_sessions
                .cached(
                    target.workspace_id(),
                    &target.scope.native.owner_person_id,
                    &target.scope.native.device_id,
                    &target.descriptor.claims.tls_certificate_sha256,
                    now
                )
                .unwrap(),
            Some(legacy)
        );
        let mut edited = target.clone();
        edited.scope.epoch = "9".repeat(32);
        rebind(&mut edited);
        assert!(runtime.pdi_client.cached(&edited, now).unwrap().is_none());
        runtime
            .pdi_client
            .bindings
            .lock()
            .unwrap()
            .entries
            .get_mut(&key)
            .unwrap()
            .idle_deadline = Instant::now();
        assert!(
            runtime.pdi_client.cached(target, now).unwrap().is_none(),
            "monotonic idle deadline also bounds a stalled wall clock"
        );
        runtime.clear_remote_sessions().unwrap();
        assert!(
            runtime
                .connected_personal_workspaces(&target.scope)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn pdi_client_native_online_renewal_preserves_proof_deadline_and_requires_explicit_intent() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let runtime = DesktopInterconnectState::default();
        let mut result = authentication(target);
        let now = result.session.created_at_unix_ms;
        runtime
            .pdi_client
            .remember(target, &result, 0, now)
            .unwrap();
        assert_eq!(
            require_personal_connection_intent(&runtime, &target.scope, target.workspace_id()),
            Err("remote.request_context_changed")
        );
        runtime
            .remember_remote_session("legacy-pin", result.session.clone(), now)
            .unwrap();
        require_personal_connection_intent(&runtime, &target.scope, target.workspace_id()).unwrap();
        let key = remote_session_key(
            target.workspace_id(),
            &target.scope.native.owner_person_id,
            &target.scope.native.device_id,
        );
        let observed = Instant::now();
        {
            let mut bindings = runtime.pdi_client.bindings.lock().unwrap();
            let entry = bindings.entries.get_mut(&key).unwrap();
            entry.idle_deadline = observed;
            entry.online_deadline = observed + Duration::from_secs(600);
        }
        assert!(runtime.pdi_client.cached(target, now).unwrap().is_none());
        assert!(
            !runtime
                .pdi_client
                .online_renewal_due(target, observed)
                .unwrap(),
            "expired idle authentication does not expire the separate online proof"
        );
        assert!(
            runtime
                .pdi_client
                .online_renewal_due(target, observed + Duration::from_secs(540))
                .unwrap()
        );
        assert!(
            runtime
                .pdi_client
                .online_renewal_due(target, observed + Duration::from_secs(601))
                .unwrap()
        );
        runtime
            .pdi_client
            .success(target, &result.session, now + 1)
            .unwrap();
        assert_eq!(
            runtime.pdi_client.bindings.lock().unwrap().entries[&key].online_deadline,
            observed + Duration::from_secs(600)
        );
        let gate = runtime
            .pdi_client
            .sessions
            .authentication_gate(
                target.request_fence(),
                &target.scope.native.owner_person_id,
                &target.scope.native.device_id,
            )
            .unwrap();
        let _held = gate.lock().unwrap();
        runtime
            .pdi_client
            .bindings
            .lock()
            .unwrap()
            .entries
            .get_mut(&key)
            .unwrap()
            .online_deadline = observed;
        assert!(
            runtime
                .pdi_client
                .online_renewal_due(target, observed)
                .unwrap()
        );
        result.handshake_sequence = 2;
        result.session.session_id = "9".repeat(32);
        runtime
            .pdi_client
            .remember(target, &result, 0, now)
            .unwrap();
        assert!(
            !runtime
                .pdi_client
                .online_renewal_due(target, observed)
                .unwrap(),
            "a fresh handshake under the gate makes a queued renewal unnecessary"
        );
        runtime
            .invalidate_remote_session(target.workspace_id())
            .unwrap();
        assert_eq!(
            require_personal_connection_intent(&runtime, &target.scope, target.workspace_id()),
            Err("remote.request_context_changed")
        );
    }

    #[test]
    fn pdi_client_failed_cache_cleanup_does_not_skip_original_legacy_disconnect() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let runtime = DesktopInterconnectState::default();
        let session = authentication(target).session;
        runtime
            .client_sessions
            .remember("pin", session.clone(), session.created_at_unix_ms)
            .unwrap();
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _held = runtime.pdi_client.bindings.lock().unwrap();
            panic!("synthetic PDI cache poison");
        }));
        assert!(poisoned.is_err());
        assert_eq!(
            runtime.invalidate_remote_session(target.workspace_id()),
            Err("remote.session_cache_unavailable")
        );
        assert!(
            runtime
                .connected_personal_workspaces(&target.scope)
                .unwrap()
                .is_empty()
        );
        runtime
            .client_sessions
            .remember("pin", session.clone(), session.created_at_unix_ms)
            .unwrap();
        assert_eq!(
            runtime.clear_remote_sessions(),
            Err("remote.session_cache_unavailable")
        );
        assert!(
            runtime
                .connected_personal_workspaces(&target.scope)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn pdi_client_clear_fences_inflight_install_and_authentication_gates_use_the_exact_request() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let state = PdiClientState::default();
        let result = authentication(target);
        let first = state
            .sessions
            .authentication_gate(target.request_fence(), "person", "device")
            .unwrap();
        let same = state
            .sessions
            .authentication_gate(target.request_fence(), "person", "device")
            .unwrap();
        let other = state
            .sessions
            .authentication_gate("another-request-fence", "person", "device")
            .unwrap();
        assert!(Arc::ptr_eq(&first, &same));
        assert!(!Arc::ptr_eq(&first, &other));
        let epoch = state.epoch().unwrap();
        state.clear().unwrap();
        assert_eq!(
            state.remember(target, &result, epoch, result.session.created_at_unix_ms),
            Err("remote.request_context_changed")
        );
        state
            .remember(
                target,
                &result,
                state.epoch().unwrap(),
                result.session.created_at_unix_ms,
            )
            .unwrap();
        state.disconnect(target.workspace_id()).unwrap();
        assert!(
            state
                .cached(target, result.session.created_at_unix_ms)
                .unwrap()
                .is_none()
        );
        state.bindings.lock().unwrap().epoch = u64::MAX;
        assert!(state.clear().is_err());
        assert!(state.epoch().is_err());
    }

    #[test]
    fn pdi_client_request_uses_fixed_native_author_and_full_canonical_mutation_binding() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let session = authentication(target).session;
        let payload = publish_payload(target);
        let original = request(
            target,
            &session,
            "pdi.publish",
            payload.clone(),
            RemoteRequestEffect::Mutation,
        )
        .unwrap();
        let mut changed = payload.clone();
        changed["body"] = json!("Changed body");
        let changed = request(
            target,
            &session,
            "pdi.publish",
            changed,
            RemoteRequestEffect::Mutation,
        )
        .unwrap();
        assert_eq!(
            original.idempotency.as_ref().unwrap().key,
            changed.idempotency.as_ref().unwrap().key
        );
        assert_ne!(
            original.idempotency.as_ref().unwrap().request_fingerprint,
            changed.idempotency.as_ref().unwrap().request_fingerprint
        );
        let mut forged = payload;
        forged["author"]["source_device_id"] = json!(target.owner_device_id());
        assert!(
            request(
                target,
                &session,
                "pdi.publish",
                forged,
                RemoteRequestEffect::Mutation
            )
            .is_err()
        );
        assert!(
            request(
                target,
                &session,
                "pdi.group_manage",
                json!({}),
                RemoteRequestEffect::ReadOnly
            )
            .is_err()
        );
        assert!(
            request(
                target,
                &session,
                "pdi.groups",
                json!({"cursor":null,"limit":40}),
                RemoteRequestEffect::Mutation
            )
            .is_err()
        );
        let create = json!({"mutation_id":"group-id", "display_name":"Group", "participants":[]});
        let group = request(
            target,
            &session,
            "pdi.group_create",
            create,
            RemoteRequestEffect::Mutation,
        )
        .unwrap();
        assert_eq!(
            group.idempotency.as_ref().unwrap().scope,
            "pdi.group_create"
        );
    }

    #[test]
    fn personal_live_request_is_exact_readonly_without_a_replay_or_internal_scope() {
        let fixture=TestTarget::new();
        let target=&fixture.target;
        let session=authentication(target).session;
        let payload=json!({"conversation_id":"1".repeat(32),"epoch":"view-1"});
        let captured=request(target,&session,"pdi.live_poll",payload.clone(),RemoteRequestEffect::ReadOnly).unwrap();
        assert!(captured.idempotency.is_none());
        assert!(request(target,&session,"pdi.live_poll",payload.clone(),RemoteRequestEffect::Mutation).is_err());
        for key in ["scope_id","data_binding","host_source_ref","author","cursor","timeout"] {
            let mut wrong=payload.clone();wrong[key]=json!("not-authority");
            assert!(request(target,&session,"pdi.live_poll",wrong,RemoteRequestEffect::ReadOnly).is_err(),"{key}");
        }
        for epoch in ["", "bad epoch", "bad\0epoch"] {
            assert!(request(target,&session,"pdi.live_poll",json!({"conversation_id":"1".repeat(32),"epoch":epoch}),RemoteRequestEffect::ReadOnly).is_err());
        }
    }

    #[test]
    fn personal_live_result_binds_epoch_host_thread_channel_and_typed_author() {
        let fixture=TestTarget::new();let target=&fixture.target;
        let session=authentication(target).session;
        let golden:Value=serde_json::from_str(include_str!("../../../../crates/yichen-server/tests/fixtures/personal_live_poll_v1.json")).unwrap();
        let captured=request(target,&session,"pdi.live_poll",golden["request"].clone(),RemoteRequestEffect::ReadOnly).unwrap();
        let fresh=golden["published"].clone();
        assert_eq!(fresh["event"]["workspace_id"],target.workspace_id());
        for protocol in [ClientProtocol::Legacy,ClientProtocol::Relay] {
            assert!(session_response_for(target,&captured,success(&captured,fresh.clone()),protocol).is_ok());
            assert!(session_response_for(target,&captured,success(&captured,golden["idle"].clone()),protocol).is_ok());
            for (pointer,value) in [("/epoch",json!("stale")),("/event/workspace_id",json!("other-host")),
                ("/event/conversation_id",json!("4".repeat(32))),("/event/channel",json!("server_framework")),
                ("/event/text",json!("")),("/event/author_id",json!(""))] {
                let mut wrong=fresh.clone();*wrong.pointer_mut(pointer).unwrap()=value;
                assert!(session_response_for(target,&captured,success(&captured,wrong),protocol).is_err(),"{pointer}");
            }
            let mut wrong=fresh.clone();wrong["internal_scope"]=json!("forged");
            assert!(session_response_for(target,&captured,success(&captured,wrong),protocol).is_err());
        }
    }

    #[test]
    fn pdi_client_responses_bind_trace_request_receipt_and_explicit_pre_admission_failure() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let session = authentication(target).session;
        let payload = publish_payload(target);
        let mut quoted = payload.clone();
        quoted["reply_to_message_id"] = json!("a".repeat(32));
        let quoted_request = request(target, &session, "pdi.publish", quoted.clone(), RemoteRequestEffect::Mutation).unwrap();
        let request = request(
            target,
            &session,
            "pdi.publish",
            payload.clone(),
            RemoteRequestEffect::Mutation,
        )
        .unwrap();
        let receipt = json!({"status":"published", "mutation_id":"frozen-mutation", "message":{
            "message_id":"message", "mutation_id":"frozen-mutation", "conversation_id":"conversation", "body":"Frozen body",
            "created_at_ms":1_000, "author":payload["author"]}});
        assert_eq!(
            session_response(target, &request, success(&request, receipt.clone())).unwrap(),
            receipt
        );
        let mut quoted_receipt = receipt.clone();
        quoted_receipt["message"]["reply_to_message_id"] = quoted["reply_to_message_id"].clone();
        assert_eq!(session_response_for(target, &quoted_request, success(&quoted_request, quoted_receipt.clone()), ClientProtocol::Relay).unwrap(), quoted_receipt);
        quoted_receipt["message"]["reply_to_message_id"] = json!("b".repeat(32));
        assert_eq!(session_response_for(target, &quoted_request, success(&quoted_request, quoted_receipt), ClientProtocol::Relay), Err(("remote.response_binding_invalid", true)));
        assert_eq!(session_response_for(target, &quoted_request, success(&quoted_request, receipt.clone()), ClientProtocol::Relay), Err(("remote.response_binding_invalid", true)));
        let mut altered = receipt.clone();
        altered["message"]["body"] = json!("Other body");
        assert_eq!(
            session_response(target, &request, success(&request, altered)),
            Err(("remote.response_binding_invalid", true))
        );
        let mut altered = success(&request, receipt);
        let RemoteWireResponse::Session { response } = &mut altered else {
            unreachable!()
        };
        response.request_id = "f".repeat(32);
        assert_eq!(
            session_response(target, &request, altered),
            Err(("remote.response_binding_invalid", true))
        );
        assert_eq!(
            session_response(
                target,
                &request,
                failure(&request, "remote.session_expired", Some(false))
            ),
            Err(("remote.session_expired", false))
        );
        assert_eq!(
            session_response(
                target,
                &request,
                failure(&request, "remote.session_expired", None)
            ),
            Err(("remote.response_binding_invalid", true))
        );
        assert_eq!(
            session_response(
                target,
                &request,
                failure(&request, "workspace.outcome_unknown", Some(true))
            ),
            Err(("workspace.outcome_unknown", true))
        );
    }

    #[test]
    fn pdi_client_authentication_rejects_cross_source_member_and_extra_capabilities() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let result = authentication(target);
        let now = result.session.created_at_unix_ms;
        validate_authentication(target, &result, now).unwrap();
        for change in [
            "source_device",
            "source_workspace",
            "person",
            "device",
            "server",
            "member",
            "capability",
            "lifetime",
        ] {
            let mut altered = result.clone();
            match change {
                "source_device" => altered.source_device_id = "f".repeat(32),
                "source_workspace" => altered.source_workspace_id = "f".repeat(32),
                "person" => altered.session.person_id = "f".repeat(64),
                "device" => altered.session.device_id = "f".repeat(32),
                "server" => altered.session.server_id = Some("f".repeat(32)),
                "member" => altered.session.member_id = Some("f".repeat(32)),
                "capability" => altered
                    .session
                    .granted_capabilities
                    .push("workspace.admin".into()),
                "lifetime" => altered.session.expires_at_unix_ms += 1,
                _ => unreachable!(),
            }
            assert!(
                validate_authentication(target, &altered, now).is_err(),
                "{change}"
            );
        }
    }

    fn relay_issued(target: &VerifiedPdiTarget) -> Value {
        let origin = json!({"version":1,"kind":"personal","workspace_id":target.workspace_id(),
            "actor_ref":"a".repeat(32),"native_author":{
                "person_id":target.scope.native.owner_person_id,"device_id":target.scope.native.device_id,
                "source_workspace_id":target.scope.native.personal_workspace_id,
                "native_principal_id":target.scope.native.native_principal_id},"source_ref":null});
        let event = json!({"event_id":"b".repeat(32),"actor":{"kind":yichen_contracts::PdiRelayActorKind::User,
            "account_id":target.scope.native.owner_person_id,"display_name":"Human"},
            "conversation":{"id":"c".repeat(32),"kind":"group"},"text":"Original event",
            "timestamp_ms":1000,"origin":origin});
        let issued = json!({"event":event,"directory_revision":"17","delivery":{
            "scope":{"kind":"personal","workspace_id":target.workspace_id()},
            "recipient_actor_ref":"d".repeat(32),"target_source_ref":target.receiver_source_ref(),
            "event_id":event["event_id"],
            "event_sha256":yichen_contracts::pdi_relay_canonical_sha256(&event).unwrap(),
            "origin_sha256":yichen_contracts::pdi_relay_canonical_sha256(&origin).unwrap()}});
        let typed: yichen_contracts::PdiIssuedEventSourceV3 = serde_json::from_value(issued.clone())
            .expect("relay fixture must use the original EventV3 serializer shape");
        typed.validate().expect("relay fixture must retain the exact frozen event and origin hashes");
        issued
    }

    #[test]
    fn pdi_selection_fence_rejects_switches_clear_and_same_protocol_aba() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let mut state = CacheBindings::default();
        let old = PdiSourceSelection::capture(&state, target).unwrap();
        old.check_bindings(&state).unwrap();
        state.relay_sources.insert(target.stable_namespace.clone(), target.request_fence.clone());
        assert_eq!(old.check_bindings(&state), Err("remote.request_context_changed"));
        let relay = PdiSourceSelection::capture(&state, target).unwrap();
        PdiClientState::advance_epoch(&mut state).unwrap();
        state.relay_sources.clear();
        assert_eq!(old.check_bindings(&state), Err("remote.request_context_changed"));
        state.relay_sources.insert(target.stable_namespace.clone(), target.request_fence.clone());
        assert_eq!(relay.check_bindings(&state), Err("remote.request_context_changed"));
        let current = PdiSourceSelection::capture(&state, target).unwrap();
        current.check_bindings(&state).unwrap();
        state.disabled = true;
        assert_eq!(current.check_bindings(&state), Err("remote.request_context_changed"));
    }

    #[test]
    fn pdi_relay_cache_and_authentication_never_reuse_the_other_version() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let state = PdiClientState::default();
        let legacy = authentication(target);
        let now = legacy.session.created_at_unix_ms;
        state.remember(target, &legacy, 0, now).unwrap();
        assert!(state.cached_for(target, now, ClientProtocol::Legacy).unwrap().is_some());
        assert!(state.cached_for(target, now, ClientProtocol::Relay).unwrap().is_none());
        assert!(validate_authentication_for(target, &legacy, now, ClientProtocol::Relay).is_err());
        state.bindings.lock().unwrap().relay_sources.insert(target.stable_namespace.clone(), target.request_fence.clone());
        assert!(state.cached(target, now).unwrap().is_none());
        let mut relay = legacy.clone();
        relay.session.session_id = "9".repeat(32);
        relay.session.granted_capabilities = PDI_CLIENT_V3_CAPABILITIES.iter().map(|s| (*s).into()).collect();
        assert!(validate_authentication(target, &relay, now).is_err());
        state.remember(target, &relay, 0, now).unwrap();
        assert_eq!(state.cached(target, now).unwrap().unwrap().session_id, relay.session.session_id);
        assert!(state.cached_for(target, now, ClientProtocol::Legacy).unwrap().is_none());
        let mut changed = target.clone();
        changed.scope.epoch = "f".repeat(32);
        rebind(&mut changed);
        assert_eq!(state.protocol(&changed).unwrap(), ClientProtocol::Legacy);
        state.clear().unwrap();
        assert_eq!(state.protocol(target).unwrap(), ClientProtocol::Legacy);
    }

    #[test]
    fn pdi_appearance_endpoint_requires_the_exact_live_relay_session() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let state = PdiClientState::default();
        let mut result = authentication(target);
        let now = result.session.created_at_unix_ms;
        let endpoint: SocketAddr = "192.0.2.1:443".parse().unwrap();
        state.remember_at(target, &result, 0, now, Some(endpoint)).unwrap();
        assert!(state.authenticated_endpoint(target, &result.session, now).is_err());
        state.bindings.lock().unwrap().relay_sources.insert(
            target.stable_namespace.clone(), target.request_fence.clone());
        result.session.granted_capabilities = PDI_CLIENT_V3_CAPABILITIES.iter()
            .map(|value| (*value).into()).collect();
        result.session.session_id = "9".repeat(32);
        state.remember_at(target, &result, 0, now, Some(endpoint)).unwrap();
        assert_eq!(state.authenticated_endpoint(target, &result.session, now), Ok(endpoint));
        let old = result.session.clone();
        result.session.session_id = "8".repeat(32);
        state.remember_at(target, &result, 0, now, Some(endpoint)).unwrap();
        assert!(state.authenticated_endpoint(target, &old, now).is_err());
        state.bindings.lock().unwrap().relay_sources.clear();
        assert!(state.authenticated_endpoint(target, &result.session, now).is_err());
        state.clear().unwrap();
        assert!(state.authenticated_endpoint(target, &result.session, now).is_err());
    }

    #[test]
    fn pdi_relay_discovery_binds_both_native_sources() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let request = request(target, &authentication(target).session, "pdi.relay_scopes", json!({}), RemoteRequestEffect::ReadOnly).unwrap();
        let result = json!({"version":1,"host_source_ref":target.host_source_ref(),
            "target_source_ref":target.receiver_source_ref(),"scopes":[{"kind":"personal","workspace_id":target.workspace_id()}]});
        assert_eq!(validate_relay_result(target, &request, &result), Ok(true));
        for source in ["host_source_ref", "target_source_ref"] {
            let mut wrong = result.clone();
            wrong[source]["device_id"] = json!("f".repeat(32));
            assert!(validate_relay_result(target, &request, &wrong).is_err());
        }
        assert!(relay::validate_relay_request(target, "pdi.relay_scopes", &json!({"workspace_id":target.workspace_id()})).is_err());
    }

    #[test]
    fn pdi_relay_pull_checks_frozen_bytes_and_allows_unacknowledged_cursor_repeat() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let issued = relay_issued(target);
        let cursor = json!({"version":1,"scope":issued["delivery"]["scope"],"after_sequence":"42"});
        let request = request(target, &authentication(target).session, "pdi.pull",
            json!({"scope":issued["delivery"]["scope"],"cursor":cursor,"limit":1}), RemoteRequestEffect::ReadOnly).unwrap();
        let page = json!({"events":[issued],"next_cursor":cursor});
        assert_eq!(validate_relay_result(target, &request, &page), Ok(true));
        let mut uppercase = issued.clone();
        uppercase["event"]["actor"]["kind"] = json!("USER");
        uppercase["delivery"]["event_sha256"] = json!(
            yichen_contracts::pdi_relay_canonical_sha256(&uppercase["event"]).unwrap());
        assert!(validate_relay_result(target, &request,
            &json!({"events":[uppercase],"next_cursor":cursor})).is_err());
        let mut changed = page.clone();
        changed["events"][0]["event"]["text"] = json!("Changed");
        assert!(validate_relay_result(target, &request, &changed).is_err());
        let mut changed = page.clone();
        changed["events"].as_array_mut().unwrap().push(issued.clone());
        assert!(validate_relay_result(target, &request, &changed).is_err());
        let mut changed = page;
        changed["next_cursor"]["scope"]["workspace_id"] = json!("other");
        assert!(validate_relay_result(target, &request, &changed).is_err());
    }

    #[test]
    fn pdi_relay_ack_confirms_only_unique_exact_requested_deliveries() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let delivery = relay_issued(target)["delivery"].clone();
        let request = request(target, &authentication(target).session, "pdi.ack",
            json!({"deliveries":[delivery]}), RemoteRequestEffect::Mutation).unwrap();
        for subset in [json!([]), json!([delivery])] {
            assert_eq!(validate_relay_result(target, &request, &json!({"acknowledged_deliveries":subset})), Ok(true));
        }
        assert!(validate_relay_result(target, &request, &json!({"acknowledged_deliveries":[delivery,delivery]})).is_err());
        let mut wrong = delivery.clone();
        wrong["recipient_actor_ref"] = json!("e".repeat(32));
        assert!(validate_relay_result(target, &request, &json!({"acknowledged_deliveries":[wrong]})).is_err());
    }

    #[test]
    fn pdi_relay_source_and_receipt_preserve_exact_delivery_and_host() {
        let fixture = TestTarget::new();
        let target = &fixture.target;
        let issued = relay_issued(target);
        let source = request(target, &authentication(target).session, "pdi.event_source",
            json!({"delivery":issued["delivery"]}), RemoteRequestEffect::ReadOnly).unwrap();
        assert_eq!(validate_relay_result(target, &source, &issued), Ok(true));
        let mut retargeted = issued.clone();
        retargeted["delivery"]["target_source_ref"]["device_id"] = json!("f".repeat(32));
        assert!(validate_relay_result(target, &source, &retargeted).is_err());
        let mut changed = issued.clone();
        changed["event"]["text"] = json!("Different canonical event");
        changed["delivery"]["event_sha256"] = json!(
            yichen_contracts::pdi_relay_canonical_sha256(&changed["event"]).unwrap());
        assert!(validate_relay_result(target, &source, &changed).is_err());
        let receipt_request = request(target, &authentication(target).session, "pdi.ai_receipt",
            json!({"publication_id":"stable-publication","delivery":issued["delivery"]}), RemoteRequestEffect::ReadOnly).unwrap();
        let receipt = json!({"status":"published","publication_id":"stable-publication",
            "receipt_id":"1".repeat(32),"source_workspace_id":target.workspace_id(),"source_device_id":target.owner_device_id(),
            "event_id":issued["event"]["event_id"],"conversation_id":issued["event"]["conversation"]["id"],
            "output_sha256":"2".repeat(64),"delivery":issued["delivery"]});
        assert_eq!(validate_relay_result(target, &receipt_request, &receipt), Ok(true));
        let mut wrong = receipt;
        wrong["source_device_id"] = json!(target.scope.native.device_id);
        assert!(validate_relay_result(target, &receipt_request, &wrong).is_err());
    }
}
