//! Read-only facts from the existing session owner. This does not refresh a
//! session, infer task progress, or grant permission to resume a transfer.
use super::*;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ServerDeviceConnectionKey {
    pub workspace_id: String,
    pub member_id: String,
    pub device_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerDeviceConnectionState {
    Connected,
    Disconnected { since_unix_ms: u64 },
    Ineligible,
}

/// Historical authenticated success is a clock fact, not a current session or
/// permission grant. In particular, Connected alone can mean an unexpired
/// older session and cannot cancel an original transfer's interruption clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerDeviceConnectionObservation {
    pub state: ServerDeviceConnectionState,
    pub last_success_at_unix_ms: u64,
}

impl PostgresSessionStore {
    /// A finite maintenance batch can share one observation per exact device.
    /// Missing or unreadable evidence is an error, never proof of disconnection.
    pub fn device_connection_states(&self, keys: &[ServerDeviceConnectionKey], now: u64)
        -> Result<BTreeMap<ServerDeviceConnectionKey, ServerDeviceConnectionState>, ServerSessionError> {
        self.device_connection_observations(keys, now).map(|observations| observations.into_iter()
            .map(|(key, observation)| (key, observation.state)).collect())
    }

    pub fn device_connection_observations(&self, keys: &[ServerDeviceConnectionKey], now: u64)
        -> Result<BTreeMap<ServerDeviceConnectionKey, ServerDeviceConnectionObservation>, ServerSessionError> {
        validate_keys(keys, now)?;
        let mut states = BTreeMap::new();
        if keys.is_empty() { return Ok(states); }
        let mut client = self.lock_client()?;
        let mut tx = client.build_transaction()
            .isolation_level(postgres::IsolationLevel::RepeatableRead).read_only(true)
            .start().map_err(|_| ServerSessionError::database())?;
        for key in keys {
            if states.contains_key(key) { continue; }
            states.insert(key.clone(), read_observation(&mut tx, key, now)?);
        }
        tx.commit().map_err(|_| ServerSessionError::database())?;
        Ok(states)
    }

    /// The owner must already hold its original operation/range exclusion and
    /// retain it through its later task CAS. This callback only decides a
    /// lease-bound claim: no task/database/file IO may run inside it. Session
    /// refresh and successful-interaction publication use this same mutex, so
    /// their publication is ordered with the claim, not with a stale snapshot.
    pub fn with_device_connection_observation<T>(&self, key: &ServerDeviceConnectionKey, now: u64,
        decide: impl FnOnce(ServerDeviceConnectionObservation) -> T) -> Result<T, ServerSessionError> {
        validate_keys(std::slice::from_ref(key), now)?;
        let mut client = match self.client.try_lock() {
            Ok(client) => client,
            Err(std::sync::TryLockError::WouldBlock) => return Err(ServerSessionError::new(ServerSessionErrorKind::Unavailable)),
            Err(_) => return Err(ServerSessionError::database()),
        };
        let mut tx = client.build_transaction()
            .isolation_level(postgres::IsolationLevel::RepeatableRead).read_only(true)
            .start().map_err(|_| ServerSessionError::database())?;
        let observation = read_observation(&mut tx, key, now)?;
        tx.commit().map_err(|_| ServerSessionError::database())?;
        let decision = decide(observation);
        drop(client);
        Ok(decision)
    }
}

fn validate_keys(keys: &[ServerDeviceConnectionKey], now: u64) -> Result<(), ServerSessionError> {
    if keys.len() > 32 || now == 0 { return Err(ServerSessionError::new(ServerSessionErrorKind::InvalidInput)); }
    for key in keys {
        validate_hex(&key.workspace_id, 32)?;
        validate_hex(&key.member_id, 32)?;
        validate_hex(&key.device_id, 32)?;
    }
    Ok(())
}

fn read_observation(tx: &mut postgres::Transaction<'_>, key: &ServerDeviceConnectionKey, now: u64)
    -> Result<ServerDeviceConnectionObservation, ServerSessionError> {
    let rows = tx.query(
        "SELECT session_id, workspace_id, server_id, member_id, person_id, device_id,
                policy_generation, state, created_at_unix_ms, last_seen_at_unix_ms,
                idle_expires_at_unix_ms, expires_at_unix_ms, account_authorization_json
         FROM yichen_server.short_sessions
         WHERE workspace_id=$1 AND member_id=$2 AND device_id=$3
         ORDER BY created_at_unix_ms DESC,session_id DESC LIMIT $4",
        &[&key.workspace_id, &key.member_id, &key.device_id, &MAX_SESSIONS_PER_MEMBER_DEVICE])
        .map_err(|_| ServerSessionError::database())?;
    if rows.is_empty() { return Err(ServerSessionError::new(ServerSessionErrorKind::Unavailable)); }
    let mut eligible = false;
    let mut active = false;
    let mut last_seen = None;
    let mut historical_success = None;
    for row in rows {
        let record = row_to_session(&row)?;
        historical_success = Some(historical_success.unwrap_or(0).max(record.last_seen_at_unix_ms));
        if !session_policy_is_current(tx, &record, now)? { continue; }
        eligible = true;
        if record.state == ServerSessionState::Active { active |= !record.expired_at(now); }
        if record.state != ServerSessionState::Revoked {
            last_seen = Some(last_seen.unwrap_or(0).max(record.last_seen_at_unix_ms));
        }
    }
    let interaction = tx.query_opt(
        "SELECT last_successful_interaction_at_unix_ms
         FROM yichen_server.member_device_interactions
         WHERE workspace_id=$1 AND member_id=$2 AND device_id=$3",
        &[&key.workspace_id, &key.member_id, &key.device_id])
        .map_err(|_| ServerSessionError::database())?
        .map(|row| from_i64(row.get(0))).transpose()?;
    let last_success_at_unix_ms = interaction.into_iter().chain(historical_success).max()
        .ok_or_else(|| ServerSessionError::new(ServerSessionErrorKind::Unavailable))?;
    if last_success_at_unix_ms == 0 || last_success_at_unix_ms > now {
        return Err(ServerSessionError::new(ServerSessionErrorKind::CorruptRecord));
    }
    let state = if eligible { observed_state(active, interaction.into_iter().chain(last_seen).max(), now)? }
        else { ServerDeviceConnectionState::Ineligible };
    Ok(ServerDeviceConnectionObservation { state, last_success_at_unix_ms })
}

fn observed_state(active: bool, last_success: Option<u64>, now: u64)
    -> Result<ServerDeviceConnectionState, ServerSessionError> {
    if last_success.is_some_and(|last| last == 0 || last > now) {
        return Err(ServerSessionError::new(ServerSessionErrorKind::CorruptRecord));
    }
    if active { return Ok(ServerDeviceConnectionState::Connected); }
    let last = last_success.ok_or_else(|| ServerSessionError::new(ServerSessionErrorKind::Unavailable))?;
    if crate::workspace_connection_is_live(last, now) {
        Ok(ServerDeviceConnectionState::Connected)
    } else {
        Ok(ServerDeviceConnectionState::Disconnected {
            since_unix_ms: last.checked_add(crate::WORKSPACE_DISCONNECT_GRACE_MS)
                .ok_or_else(|| ServerSessionError::new(ServerSessionErrorKind::CorruptRecord))?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_device_loss_keeps_original_grace_and_absent_evidence_is_not_loss() {
        let last = 10_000;
        let boundary = last + crate::WORKSPACE_DISCONNECT_GRACE_MS;
        assert_eq!(observed_state(false, Some(last), boundary).unwrap(), ServerDeviceConnectionState::Connected);
        assert_eq!(observed_state(false, Some(last), boundary + 1).unwrap(),
            ServerDeviceConnectionState::Disconnected { since_unix_ms: boundary });
        // A new valid session on this same device prevents old-session expiry
        // from masquerading as device loss. Another device is never queried.
        assert_eq!(observed_state(true, Some(last), boundary + 1).unwrap(), ServerDeviceConnectionState::Connected);
        assert_eq!(observed_state(false, None, boundary).unwrap_err().kind(), ServerSessionErrorKind::Unavailable);
        assert_eq!(observed_state(false, Some(boundary + 1), boundary).unwrap_err().kind(), ServerSessionErrorKind::CorruptRecord);
    }
}
