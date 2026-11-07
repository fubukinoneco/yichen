use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, TryLockError};

use yichen_contracts::{RemoteAuthenticatedSession, RemoteAuthenticatedSessionKind};

const IDLE_TIMEOUT_MS: u64 = 15 * 60 * 1_000;
const MAX_SESSIONS: usize = 64;
const MAX_AUTHENTICATION_GATES: usize = 128;
const MAX_TRUSTED_DEVICE_INTENTS: usize = 128;

#[derive(Clone)]
struct CachedRemoteSession {
    certificate_sha256: String,
    session: RemoteAuthenticatedSession,
    last_success_at_unix_ms: u64,
}

impl CachedRemoteSession {
    fn is_current_at(&self, now: u64) -> bool {
        now < self.session.expires_at_unix_ms
            && now < self.last_success_at_unix_ms.saturating_add(IDLE_TIMEOUT_MS)
    }
}

#[derive(Default)]
pub struct ClientSessionState {
    sessions: Mutex<BTreeMap<String, CachedRemoteSession>>,
    server_intents: Mutex<BTreeMap<String, String>>,
    trusted_device_intents: Mutex<BTreeMap<String, String>>,
    authentication: Mutex<BTreeMap<String, Arc<Mutex<()>>>>,
}

#[must_use]
pub fn remote_session_key(workspace_id: &str, person_id: &str, device_id: &str) -> String {
    format!("{workspace_id}\0{person_id}\0{device_id}")
}

impl ClientSessionState {
    pub fn cached(
        &self,
        workspace_id: &str,
        person_id: &str,
        device_id: &str,
        certificate_sha256: &str,
        now: u64,
    ) -> Result<Option<RemoteAuthenticatedSession>, &'static str> {
        let key = remote_session_key(workspace_id, person_id, device_id);
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        sessions.retain(|_, cached| cached.is_current_at(now));
        Ok(sessions.get(&key).and_then(|cached| {
            (cached.certificate_sha256 == certificate_sha256).then(|| cached.session.clone())
        }))
    }

    /// Observes the original cache without waiting, refreshing, or retiring entries.
    pub fn try_cached(
        &self,
        workspace_id: &str,
        person_id: &str,
        device_id: &str,
        certificate_sha256: &str,
        now: u64,
    ) -> Result<Option<RemoteAuthenticatedSession>, &'static str> {
        let key = remote_session_key(workspace_id, person_id, device_id);
        let sessions = self.sessions.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "remote.control_busy",
            TryLockError::Poisoned(_) => "remote.session_cache_unavailable",
        })?;
        Ok(sessions.get(&key).and_then(|cached| {
            (cached.certificate_sha256 == certificate_sha256 && cached.is_current_at(now))
                .then(|| cached.session.clone())
        }))
    }

    /// Read-only evidence of an already verified native success. This may
    /// describe an expired session and never grants authentication or refresh.
    /// None is absent evidence, not proof that a source never reconnected.
    pub fn try_last_success(
        &self,
        workspace_id: &str,
        person_id: &str,
        device_id: &str,
        certificate_sha256: &str,
        member_id: &str,
    ) -> Result<Option<(RemoteAuthenticatedSession, u64)>, &'static str> {
        let key = remote_session_key(workspace_id, person_id, device_id);
        let sessions = self.sessions.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "remote.control_busy",
            TryLockError::Poisoned(_) => "remote.session_cache_unavailable",
        })?;
        Ok(sessions.get(&key).and_then(|cached| {
            (cached.certificate_sha256 == certificate_sha256
                && cached.session.kind == RemoteAuthenticatedSessionKind::ServerMember
                && cached.session.workspace_id == workspace_id
                && cached.session.person_id == person_id
                && cached.session.device_id == device_id
                && cached.session.member_id.as_deref() == Some(member_id))
            .then(|| (cached.session.clone(), cached.last_success_at_unix_ms))
        }))
    }

    pub fn remember(
        &self,
        certificate_sha256: &str,
        session: RemoteAuthenticatedSession,
        now: u64,
    ) -> Result<(), &'static str> {
        self.remember_inner(certificate_sha256, session, now, true)
    }

    /// Background authentication does not establish a new receive connection.
    pub fn remember_temporary(
        &self,
        certificate_sha256: &str,
        session: RemoteAuthenticatedSession,
        now: u64,
    ) -> Result<(), &'static str> {
        self.remember_inner(certificate_sha256, session, now, false)
    }

    fn remember_inner(
        &self,
        certificate_sha256: &str,
        session: RemoteAuthenticatedSession,
        now: u64,
        record_intent: bool,
    ) -> Result<(), &'static str> {
        let key = remote_session_key(
            &session.workspace_id,
            &session.person_id,
            &session.device_id,
        );
        if record_intent {
            match session.kind {
                RemoteAuthenticatedSessionKind::ServerMember => {
                    self.server_intents
                        .lock()
                        .map_err(|_| "remote.session_cache_unavailable")?
                        .insert(key.clone(), session.workspace_id.clone());
                }
                RemoteAuthenticatedSessionKind::TrustedDevice => {
                    let mut intents = self
                        .trusted_device_intents
                        .lock()
                        .map_err(|_| "remote.session_cache_unavailable")?;
                    if !intents.contains_key(&key) && intents.len() >= MAX_TRUSTED_DEVICE_INTENTS {
                        return Err("remote.authentication_capacity_reached");
                    }
                    intents.insert(key.clone(), session.workspace_id.clone());
                }
            }
        }
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        sessions.insert(
            key,
            CachedRemoteSession {
                certificate_sha256: certificate_sha256.to_owned(),
                session,
                last_success_at_unix_ms: now,
            },
        );
        while sessions.len() > MAX_SESSIONS {
            let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, cached)| cached.last_success_at_unix_ms)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            sessions.remove(&oldest);
        }
        Ok(())
    }

    pub fn mark_success(
        &self,
        session: &RemoteAuthenticatedSession,
        now: u64,
    ) -> Result<(), &'static str> {
        let key = remote_session_key(
            &session.workspace_id,
            &session.person_id,
            &session.device_id,
        );
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        if let Some(cached) = sessions.get_mut(&key)
            && cached.session.session_id == session.session_id
        {
            cached.last_success_at_unix_ms = now;
            cached.session.idle_expires_at_unix_ms = now
                .saturating_add(IDLE_TIMEOUT_MS)
                .min(cached.session.expires_at_unix_ms);
        }
        Ok(())
    }

    pub fn disconnect(&self, workspace_id: &str) -> Result<(), &'static str> {
        self.server_intents
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?
            .retain(|_, workspace| workspace != workspace_id);
        self.trusted_device_intents
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?
            .retain(|_, workspace| workspace != workspace_id);
        self.sessions
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?
            .retain(|_, cached| cached.session.workspace_id != workspace_id);
        Ok(())
    }

    /// Expiry retires authentication, not the user's connection intent.
    pub fn invalidate_if_current(
        &self,
        session: &RemoteAuthenticatedSession,
    ) -> Result<bool, &'static str> {
        let key = remote_session_key(
            &session.workspace_id,
            &session.person_id,
            &session.device_id,
        );
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        let current = sessions
            .get(&key)
            .is_some_and(|cached| cached.session.session_id == session.session_id);
        if current {
            sessions.remove(&key);
        }
        Ok(current)
    }

    pub fn clear(&self) -> Result<(), &'static str> {
        self.server_intents
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?
            .clear();
        self.trusted_device_intents
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?
            .clear();
        self.sessions
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?
            .clear();
        self.authentication
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?
            .retain(|_, gate| Arc::strong_count(gate) > 1);
        Ok(())
    }

    pub fn connected_workspaces(
        &self,
        person_id: &str,
        device_id: &str,
    ) -> Result<Vec<String>, &'static str> {
        Ok(self
            .server_intents
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?
            .iter()
            .filter(|(key, workspace)| **key == remote_session_key(workspace, person_id, device_id))
            .map(|(_, workspace)| workspace.clone())
            .collect())
    }

    /// Only explicit native TrustedDevice connections are receive intents.
    pub fn connected_personal_workspaces(
        &self,
        person_id: &str,
        device_id: &str,
    ) -> Result<Vec<String>, &'static str> {
        Ok(self
            .trusted_device_intents
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?
            .iter()
            .filter(|(key, workspace)| **key == remote_session_key(workspace, person_id, device_id))
            .map(|(_, workspace)| workspace.clone())
            .collect())
    }

    pub fn authentication_gate(
        &self,
        workspace_id: &str,
        person_id: &str,
        device_id: &str,
    ) -> Result<Arc<Mutex<()>>, &'static str> {
        let key = remote_session_key(workspace_id, person_id, device_id);
        let mut gates = self
            .authentication
            .lock()
            .map_err(|_| "remote.session_cache_unavailable")?;
        if let Some(gate) = gates.get(&key) {
            return Ok(Arc::clone(gate));
        }
        if gates.len() >= MAX_AUTHENTICATION_GATES {
            gates.retain(|_, gate| Arc::strong_count(gate) > 1);
        }
        if gates.len() >= MAX_AUTHENTICATION_GATES {
            return Err("remote.authentication_capacity_reached");
        }
        let gate = Arc::new(Mutex::new(()));
        gates.insert(key, Arc::clone(&gate));
        Ok(gate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> RemoteAuthenticatedSession {
        RemoteAuthenticatedSession {
            schema_version: yichen_contracts::REMOTE_AUTH_SESSION_SCHEMA_VERSION,
            session_id: "1".repeat(32),
            kind: RemoteAuthenticatedSessionKind::ServerMember,
            server_id: Some("2".repeat(32)),
            workspace_id: "3".repeat(32),
            person_id: "4".repeat(32),
            device_id: "5".repeat(32),
            member_id: Some("6".repeat(32)),
            granted_capabilities: vec!["workspace.read".into()],
            policy_generation: 1,
            created_at_unix_ms: 1_000,
            idle_expires_at_unix_ms: 1_000 + IDLE_TIMEOUT_MS,
            expires_at_unix_ms: 1_000 + IDLE_TIMEOUT_MS * 2,
        }
    }

    fn personal_session() -> RemoteAuthenticatedSession {
        RemoteAuthenticatedSession {
            kind: RemoteAuthenticatedSessionKind::TrustedDevice,
            server_id: None,
            member_id: None,
            workspace_id: "7".repeat(32),
            ..session()
        }
    }

    #[test]
    fn personal_connection_intent_survives_expiry_and_invalidation_but_not_disconnect_or_clear() {
        let state = ClientSessionState::default();
        let session = personal_session();
        let now = session.created_at_unix_ms;
        state.remember("pin", session.clone(), now).unwrap();
        assert!(
            state
                .cached(
                    &session.workspace_id,
                    &session.person_id,
                    &session.device_id,
                    "pin",
                    session.expires_at_unix_ms
                )
                .unwrap()
                .is_none()
        );
        assert_eq!(
            state
                .connected_personal_workspaces(&session.person_id, &session.device_id)
                .unwrap(),
            vec![session.workspace_id.clone()]
        );
        state
            .remember_temporary("pin", session.clone(), now)
            .unwrap();
        assert!(state.invalidate_if_current(&session).unwrap());
        assert_eq!(
            state
                .connected_personal_workspaces(&session.person_id, &session.device_id)
                .unwrap(),
            vec![session.workspace_id.clone()]
        );
        state.disconnect(&session.workspace_id).unwrap();
        assert!(
            state
                .connected_personal_workspaces(&session.person_id, &session.device_id)
                .unwrap()
                .is_empty()
        );
        state.remember("pin", session.clone(), now).unwrap();
        state.clear().unwrap();
        assert!(
            state
                .connected_personal_workspaces(&session.person_id, &session.device_id)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn personal_intents_are_separate_from_server_accounts_and_independent_caches() {
        let legacy = ClientSessionState::default();
        let pdi = ClientSessionState::default();
        let personal = personal_session();
        let server = session();
        legacy
            .remember("personal-pin", personal.clone(), 1_000)
            .unwrap();
        legacy
            .remember("server-pin", server.clone(), 1_000)
            .unwrap();
        pdi.remember_temporary("personal-pin", personal.clone(), 1_000)
            .unwrap();
        assert_eq!(
            legacy
                .connected_workspaces(&server.person_id, &server.device_id)
                .unwrap(),
            vec![server.workspace_id]
        );
        assert_eq!(
            legacy
                .connected_personal_workspaces(&personal.person_id, &personal.device_id)
                .unwrap(),
            vec![personal.workspace_id.clone()]
        );
        assert!(
            legacy
                .connected_personal_workspaces("other-person", &personal.device_id)
                .unwrap()
                .is_empty()
        );
        assert!(
            legacy
                .connected_personal_workspaces(&personal.person_id, "other-device")
                .unwrap()
                .is_empty()
        );
        assert!(
            pdi.connected_personal_workspaces(&personal.person_id, &personal.device_id)
                .unwrap()
                .is_empty()
        );
        pdi.clear().unwrap();
        assert_eq!(
            legacy
                .connected_personal_workspaces(&personal.person_id, &personal.device_id)
                .unwrap(),
            vec![personal.workspace_id]
        );
    }

    #[test]
    fn temporary_authentication_neither_creates_nor_clears_personal_intents() {
        let state = ClientSessionState::default();
        let mut session = personal_session();
        state
            .remember_temporary("pin", session.clone(), 1_000)
            .unwrap();
        assert!(
            state
                .connected_personal_workspaces(&session.person_id, &session.device_id)
                .unwrap()
                .is_empty()
        );
        state.remember("pin", session.clone(), 1_000).unwrap();
        session.session_id = "8".repeat(32);
        state
            .remember_temporary("pin", session.clone(), 1_001)
            .unwrap();
        assert_eq!(
            state
                .connected_personal_workspaces(&session.person_id, &session.device_id)
                .unwrap(),
            vec![session.workspace_id.clone()]
        );
        let mut other = session.clone();
        other.workspace_id = "9".repeat(32);
        state.remember_temporary("pin", other, 1_001).unwrap();
        assert_eq!(
            state
                .connected_personal_workspaces(&session.person_id, &session.device_id)
                .unwrap(),
            vec![session.workspace_id]
        );
    }

    #[test]
    fn personal_connection_intents_are_bounded_without_evicting_existing_intent() {
        let state = ClientSessionState::default();
        let mut session = personal_session();
        for index in 0..MAX_TRUSTED_DEVICE_INTENTS {
            session.workspace_id = format!("{index:032x}");
            state.remember("pin", session.clone(), 1_000).unwrap();
        }
        session.workspace_id = "f".repeat(32);
        assert_eq!(
            state.remember("pin", session.clone(), 1_000),
            Err("remote.authentication_capacity_reached")
        );
        assert_eq!(
            state
                .connected_personal_workspaces(&session.person_id, &session.device_id)
                .unwrap()
                .len(),
            MAX_TRUSTED_DEVICE_INTENTS
        );
        session.workspace_id = format!("{:032x}", 0);
        state
            .remember_temporary("pin", session.clone(), 1_001)
            .unwrap();
        state.remember("pin", session, 1_001).unwrap();
    }

    #[test]
    fn native_last_success_is_bound_readonly_and_does_not_turn_expired_evidence_into_authentication()
     {
        let state = ClientSessionState::default();
        let session = session();
        let now = session.created_at_unix_ms;
        let member = session.member_id.as_deref().unwrap();
        state.remember("pin", session.clone(), now).unwrap();
        state.mark_success(&session, now + 1).unwrap();
        let observed = state
            .try_last_success(
                &session.workspace_id,
                &session.person_id,
                &session.device_id,
                "pin",
                member,
            )
            .unwrap()
            .unwrap();
        assert_eq!(observed.1, now + 1);
        assert_eq!(observed.0.session_id, session.session_id);
        assert!(
            state
                .try_last_success(
                    &session.workspace_id,
                    &session.person_id,
                    &session.device_id,
                    "other-pin",
                    member
                )
                .unwrap()
                .is_none()
        );
        assert!(
            state
                .try_last_success(
                    &session.workspace_id,
                    &session.person_id,
                    &session.device_id,
                    "pin",
                    "other-member"
                )
                .unwrap()
                .is_none()
        );
        assert!(
            state
                .try_cached(
                    &session.workspace_id,
                    &session.person_id,
                    &session.device_id,
                    "pin",
                    session.expires_at_unix_ms
                )
                .unwrap()
                .is_none()
        );
        assert_eq!(state.sessions.lock().unwrap().len(), 1);
        let held = state.sessions.lock().unwrap();
        assert_eq!(
            state.try_last_success(
                &session.workspace_id,
                &session.person_id,
                &session.device_id,
                "pin",
                member
            ),
            Err("remote.control_busy")
        );
        drop(held);
        state.disconnect(&session.workspace_id).unwrap();
        assert!(
            state
                .try_last_success(
                    &session.workspace_id,
                    &session.person_id,
                    &session.device_id,
                    "pin",
                    member
                )
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn try_cached_contention_preserves_original_session_and_connection_intent() {
        let state = ClientSessionState::default();
        let session = session();
        let now = session.created_at_unix_ms;
        state.remember("pin", session.clone(), now).unwrap();
        let held = state.sessions.lock().unwrap();
        assert_eq!(
            state.try_cached(
                &session.workspace_id,
                &session.person_id,
                &session.device_id,
                "pin",
                now
            ),
            Err("remote.control_busy")
        );
        assert_eq!(held.len(), 1);
        drop(held);
        assert_eq!(
            state
                .try_cached(
                    &session.workspace_id,
                    &session.person_id,
                    &session.device_id,
                    "pin",
                    now
                )
                .unwrap(),
            Some(session.clone())
        );
        assert_eq!(
            state
                .connected_workspaces(&session.person_id, &session.device_id)
                .unwrap(),
            vec![session.workspace_id]
        );
    }

    #[test]
    fn try_cached_requires_original_binding_and_expiry_without_mutating_the_cache() {
        let state = ClientSessionState::default();
        let session = session();
        let now = session.created_at_unix_ms;
        state.remember("pin", session.clone(), now).unwrap();
        for (workspace, person, device, pin, observed) in [
            (
                "other",
                session.person_id.as_str(),
                session.device_id.as_str(),
                "pin",
                now,
            ),
            (
                session.workspace_id.as_str(),
                "other",
                session.device_id.as_str(),
                "pin",
                now,
            ),
            (
                session.workspace_id.as_str(),
                session.person_id.as_str(),
                "other",
                "pin",
                now,
            ),
            (
                session.workspace_id.as_str(),
                session.person_id.as_str(),
                session.device_id.as_str(),
                "other",
                now,
            ),
            (
                session.workspace_id.as_str(),
                session.person_id.as_str(),
                session.device_id.as_str(),
                "pin",
                now + IDLE_TIMEOUT_MS,
            ),
            (
                session.workspace_id.as_str(),
                session.person_id.as_str(),
                session.device_id.as_str(),
                "pin",
                session.expires_at_unix_ms,
            ),
        ] {
            assert!(
                state
                    .try_cached(workspace, person, device, pin, observed)
                    .unwrap()
                    .is_none()
            );
        }
        assert_eq!(state.sessions.lock().unwrap().len(), 1);
        state
            .mark_success(&session, now + IDLE_TIMEOUT_MS - 1)
            .unwrap();
        assert!(
            state
                .try_cached(
                    &session.workspace_id,
                    &session.person_id,
                    &session.device_id,
                    "pin",
                    now + IDLE_TIMEOUT_MS
                )
                .unwrap()
                .is_some()
        );
        assert!(
            state
                .try_cached(
                    &session.workspace_id,
                    &session.person_id,
                    &session.device_id,
                    "pin",
                    session.expires_at_unix_ms - 1
                )
                .unwrap()
                .is_none()
        );
        state
            .mark_success(&session, session.expires_at_unix_ms - 1)
            .unwrap();
        assert!(
            state
                .try_cached(
                    &session.workspace_id,
                    &session.person_id,
                    &session.device_id,
                    "pin",
                    session.expires_at_unix_ms
                )
                .unwrap()
                .is_none()
        );
        let guard = state.sessions.lock().unwrap();
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = guard;
            panic!("synthetic cache poison");
        }));
        assert!(poisoned.is_err());
        assert_eq!(
            state.try_cached(
                &session.workspace_id,
                &session.person_id,
                &session.device_id,
                "pin",
                now
            ),
            Err("remote.session_cache_unavailable")
        );
    }
}
