use super::*;

const MAX_PENDING_CLOSES: usize = 384;

/// Private delivery metadata in the existing source-bound connection store.
/// Never projected in KnownWorkspaceConnection or used as window authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingFileWindowClose {
    pub device_id: String,
    pub workspace_id: String,
    pub server_id: String,
    pub server_public_key: String,
    pub member_id: String,
    pub window_key: String,
}
impl PendingFileWindowClose {
    pub(crate) fn from_connection(connection: &KnownWorkspaceConnection, device_id: &str, window_key: &str) -> Result<Self, &'static str> {
        let WorkspaceInvitation::Server { server_license } = decode_invitation_code(&connection.invitation_code)
            .map_err(|_| "workspace.invitation_invalid")? else { return Err("workspace.invitation_target_mismatch"); };
        let card = connection.member_card.as_ref().ok_or("remote.resource_binding_invalid")?;
        let result = Self { device_id: device_id.into(), workspace_id: connection.workspace_id.clone(),
            server_id: server_license.claims.server_id, server_public_key: server_license.claims.server_public_key,
            member_id: card.claims.member_id.clone(), window_key: window_key.into() };
        validate_pending(std::slice::from_ref(&result))?;
        if !result.matches_connection(connection) { return Err("remote.resource_binding_invalid"); }
        Ok(result)
    }
    pub(crate) fn matches_connection(&self, connection: &KnownWorkspaceConnection) -> bool {
        let Some(card) = &connection.member_card else { return false; };
        if connection.kind != WorkspaceEntryKind::Server || connection.workspace_id != self.workspace_id
            || connection.server_id.as_deref() != Some(self.server_id.as_str())
            || card.claims.member_id != self.member_id || card.claims.workspace_id != self.workspace_id
            || card.claims.server_id != self.server_id { return false; }
        matches!(decode_invitation_code(&connection.invitation_code), Ok(WorkspaceInvitation::Server { server_license })
            if server_license.claims.server_id == self.server_id && server_license.claims.workspace_id == self.workspace_id
                && server_license.claims.server_public_key == self.server_public_key)
    }
}

pub(super) fn validate_pending(pending: &[PendingFileWindowClose]) -> Result<(), &'static str> {
    if pending.len() > MAX_PENDING_CLOSES { return Err("local_files.limit_exceeded"); }
    let mut keys = std::collections::BTreeSet::new();
    for close in pending {
        for (value, length) in [(&close.device_id, 32), (&close.workspace_id, 32), (&close.server_id, 32),
            (&close.server_public_key, 64), (&close.member_id, 32)] {
            if value.len() != length || !value.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
                return Err("workspace.connection_store_invalid");
            }
        }
        if close.window_key.is_empty() || close.window_key.len() > 192
            || !close.window_key.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-:".contains(&c))
            || !keys.insert((&close.device_id, &close.workspace_id, &close.server_id, &close.member_id, &close.window_key)) {
            return Err("workspace.connection_store_invalid");
        }
    }
    Ok(())
}

impl WorkspaceConnectionStore {
    pub(crate) fn queue_file_window_close(profile: &IdentityLocalProfile, expected: &KnownWorkspaceConnection,
        close: PendingFileWindowClose) -> Result<(), &'static str> {
        validate_pending(std::slice::from_ref(&close))?;
        with_store_lock(profile, |directory, owner| {
            let a = read_slot(&directory.join(STORE_SLOT_A), owner);
            let b = read_slot(&directory.join(STORE_SLOT_B), owner);
            let wire = select_current(&a, &b)?.ok_or("remote.request_context_changed")?;
            if wire.connections.iter().find(|current| current.workspace_id == expected.workspace_id) != Some(expected)
                || !close.matches_connection(expected) { return Err("remote.request_context_changed"); }
            let mut pending = wire.pending_file_window_closes.clone();
            if pending.contains(&close) { return Ok(()); }
            pending.push(close);
            save_with_file_closes_unlocked(directory, owner, wire.connections.clone(), Some(pending))
        })
    }
    pub(crate) fn pending_file_window_closes(profile: &IdentityLocalProfile, known: &KnownWorkspaceConnection,
        device_id: &str) -> Result<Vec<PendingFileWindowClose>, &'static str> {
        with_store_lock(profile, |directory, owner| {
            let a = read_slot(&directory.join(STORE_SLOT_A), owner);
            let b = read_slot(&directory.join(STORE_SLOT_B), owner);
            let Some(wire) = select_current(&a, &b)? else { return Ok(Vec::new()); };
            validate_pending(&wire.pending_file_window_closes)?;
            Ok(wire.pending_file_window_closes.iter().filter(|close|
                close.device_id == device_id && close.matches_connection(known)).cloned().collect())
        })
    }
    pub(crate) fn acknowledge_file_window_close(profile: &IdentityLocalProfile, close: &PendingFileWindowClose) -> Result<(), &'static str> {
        with_store_lock(profile, |directory, owner| {
            let a = read_slot(&directory.join(STORE_SLOT_A), owner);
            let b = read_slot(&directory.join(STORE_SLOT_B), owner);
            let Some(wire) = select_current(&a, &b)? else { return Ok(()); };
            let mut pending = wire.pending_file_window_closes.clone();
            let count = pending.len();
            pending.retain(|current| current != close);
            if count == pending.len() { return Ok(()); }
            save_with_file_closes_unlocked(directory, owner, wire.connections.clone(), Some(pending))
        })
    }
}
