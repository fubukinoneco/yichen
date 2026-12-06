use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    ServerConversationRosterAudience, ServerConversationRosterEntry, ServerConversationRosterRequest,
    ServerConversationRosterSource, ServerConversationSessionRequest, ServerMemberStatus,
};
use yichen_server::PostgresConversationStore;

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::postgres::DesktopPostgresState;
use crate::server_runtime_material::{DesktopServerRootCondition, DesktopServerRuntimeMaterial};

const PAGE_LIMIT: u32 = 64;
const MAX_SUBJECTS: usize = 512;
const UNAVAILABLE: &str = "conversation.framework.permission_roster_unavailable";

pub(super) fn read(app: &AppHandle, scope: &AuthenticatedInterconnectScope) -> Result<Value, &'static str> {
    let _activity = crate::interconnect_runtime::pdi::register_native_request(app)?;
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope)?;
    let postgres = app.state::<DesktopPostgresState>();
    let now = crate::ipc::unix_time_ms()?.max(1);
    let (status, mut subjects) = match read_registered(&identity, &postgres, scope, now) {
        Ok(Some(subjects)) => ("ready", subjects),
        Ok(None) => ("not_configured", Vec::new()),
        Err(_) => ("unavailable", Vec::new()),
    };
    identity.check_interconnect_scope(scope)?;
    subjects.insert(0, json!({
        "subject_id": scope.native.native_principal_id,
        "display_name": scope.native.display_name,
        "kind": "local_owner", "status": "active", "core_admin": true,
    }));
    Ok(json!({"server_status": status, "subjects": subjects}))
}

fn read_registered(
    identity: &DesktopIdentityState, postgres: &DesktopPostgresState, scope: &AuthenticatedInterconnectScope,
    now: u64,
) -> Result<Option<Vec<Value>>, &'static str> {
    let inspection = DesktopServerRuntimeMaterial::inspect_root_read_only(&postgres.primary_server_root(), now)?;
    let license = match inspection.condition {
        DesktopServerRootCondition::Missing => return Ok(None),
        DesktopServerRootCondition::Ready => inspection.public_material.ok_or(UNAVAILABLE)?.license,
        _ => return Err(UNAVAILABLE),
    };
    // Reuse the original server owner admission without starting PostgreSQL or repairing registration.
    let client = postgres.try_connect_primary_server_database_if_running_with_license(identity, &license)?
        .ok_or(UNAVAILABLE)?;
    let (session, client) = postgres.establish_cached_existing_owner_session(identity, client, &license, now)?;
    let store = PostgresConversationStore::new(client);
    let mut request = ServerConversationRosterRequest {
        session: ServerConversationSessionRequest {
            workspace_id: session.workspace_id,
            session_id: session.session_id,
            member_id: session.member_id,
            session_policy_generation: session.policy_generation,
        },
        after_actor_id: None,
        limit: PAGE_LIMIT,
        now_unix_ms: now,
    };
    let mut subjects = Vec::new();
    let mut governance = None;
    loop {
        let page = store.roster_for_local_host(&request).map_err(|_| UNAVAILABLE)?;
        if page.audience != ServerConversationRosterAudience::OwnerHistory
            || page.workspace_id != license.claims.workspace_id || page.server_id != license.claims.server_id
            || page.entries.first().is_some_and(|entry| {
                request.after_actor_id.as_ref().is_some_and(|after| entry.actor_id.as_str() <= after.as_str())
            })
            || subjects.len() + page.entries.len() > MAX_SUBJECTS
        {
            return Err(UNAVAILABLE);
        }
        for entry in &page.entries {
            if matches!(&entry.source, ServerConversationRosterSource::HostFramework { .. }) && governance.is_none() {
                governance = Some(beichen_core_status(postgres, scope));
            }
            subjects.push(project(&page.workspace_id, entry, governance.flatten()));
        }
        if page.next_after_actor_id.is_none() {
            break;
        }
        if subjects.len() == MAX_SUBJECTS {
            return Err(UNAVAILABLE);
        }
        request.after_actor_id = page.next_after_actor_id;
    }
    identity.check_interconnect_scope(scope)?;
    Ok(Some(subjects))
}

fn beichen_core_status(postgres: &DesktopPostgresState, scope: &AuthenticatedInterconnectScope) -> Option<(bool, u64)> {
    let client = postgres.connect_local_conversation_owner_for_scope(scope).ok()?;
    yichen_xingshi_runtime::PostgresGovernanceStore::new(client).beichen_core_status().ok()
}

fn project(workspace: &str, entry: &ServerConversationRosterEntry, governance: Option<(bool, u64)>) -> Value {
    let (kind, active, core, revision) = match &entry.source {
        ServerConversationRosterSource::Member { status, .. } => {
            ("member", *status == ServerMemberStatus::Active, Some(false), 0)
        }
        ServerConversationRosterSource::GuestAi { enabled, .. } => ("guest_ai", *enabled, Some(false), 0),
        ServerConversationRosterSource::NativeSoftware { accepting, .. } => {
            ("native_software", *accepting, Some(false), 0)
        }
        ServerConversationRosterSource::HostFramework { enabled, .. } => {
            ("host_framework", *enabled, governance.map(|(core, _)| core), governance.map_or(0, |(_, rev)| rev))
        }
    };
    let status = if core.is_none() { "unavailable" } else if active { "active" } else { "inactive" };
    json!({
        "subject_id": format!("server:{workspace}:{}", entry.actor_id),
        "display_name": entry.display_name, "kind": kind, "status": status, "core_admin": core,
        "registration_revision": revision,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roster_preserves_registered_identity_and_never_infers_core_from_self_or_software() {
        let mut entry = ServerConversationRosterEntry {
            actor_id: "a".repeat(32), display_name: "Same display name".into(), is_self: true, connection: None,
            source: ServerConversationRosterSource::Member { member_id: "a".repeat(32), status: ServerMemberStatus::Active },
        };
        let member = project("host-a", &entry, Some((true, 7)));
        assert_eq!(member["core_admin"], false);
        assert_ne!(member["subject_id"], project("host-b", &entry, None)["subject_id"]);
        entry.source = ServerConversationRosterSource::HostFramework { enabled: true, profile_revision: "1".into() };
        assert_eq!(project("host-a", &entry, None)["status"], "unavailable");
        assert_eq!(project("host-a", &entry, Some((false, 7)))["core_admin"], false);
        assert_eq!(project("host-a", &entry, Some((true, 8)))["core_admin"], true);
    }
}
