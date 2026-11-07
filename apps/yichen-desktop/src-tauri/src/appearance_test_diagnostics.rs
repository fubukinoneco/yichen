//! Test-only evidence at the actual appearance refusal, never an authority port.
use super::{DesktopIdentityState, DesktopInterconnectState, DesktopPostgresState, ServerHostContext};
use std::sync::atomic::Ordering;
use tauri::Manager;
use yichen_contracts::{ServerSessionEstablished, WorkspaceRemoteResourceRequest};
use yichen_server::ServerPixelRoomError;

pub(crate) fn stage<T>(operation: &str, phase: &'static str, result: &Result<T, ServerPixelRoomError>) {
    match result {
        Ok(_) => eprintln!("appearance qualification: operation={operation} stage={phase} result=ok"),
        Err(error) => eprintln!("appearance qualification: operation={operation} stage={phase} error_kind={:?}", error.kind()),
    }
}

pub(super) fn denial_predicates(context: &ServerHostContext, session: &ServerSessionEstablished,
    resource: &WorkspaceRemoteResourceRequest, request_now: u64) {
    let Some(app) = context.authorization_app.as_ref() else { return; };
    if app.state::<DesktopInterconnectState>().keepalive_stopped.load(Ordering::Acquire) { return; }
    let identity = app.state::<DesktopIdentityState>();
    let Ok(Some(scope)) = identity.authenticated_interconnect_scope() else { return; };
    let postgres = app.state::<DesktopPostgresState>();
    let Ok(mut client) = postgres.connect_primary_server_database_for_authorization_scope(&scope, &context.license)
        else { eprintln!("appearance refusal predicates: captured_source_unavailable"); return; };
    let target = if crate::server_pixel_room_appearance::is_write(&resource.operation)
        || resource.operation == crate::server_pixel_room_appearance::OWN_PROBE {
        session.member_id.as_str()
    } else {
        let Some(target) = resource.arguments.get("member_id").and_then(serde_json::Value::as_str) else { return; };
        target
    };
    let Ok(now) = i64::try_from(request_now) else { return; };
    let Ok(generation) = i64::try_from(session.policy_generation) else { return; };
    let row = client.query_one(
        "WITH observed_clock AS MATERIALIZED (
             SELECT FLOOR(EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint AS now_unix_ms
         ) SELECT
           s.session_id IS NOT NULL AS session_joined,
           COALESCE(s.state='active',false) AS session_active,
           COALESCE(m.status='active',false) AS member_active,
           role.role_id IS NOT NULL AS role_present,
           COALESCE(s.policy_generation=$5 AND policy.policy_generation=$5,false) AS policy_current,
           COALESCE(s.idle_expires_at_unix_ms>$4 AND s.expires_at_unix_ms>$4,false) AS ttl_current,
           COALESCE(s.last_seen_at_unix_ms>$4,false) AS seen_after_request,
           s.last_seen_at_unix_ms-$4 AS request_lag_ms,
           EXISTS (SELECT 1 FROM yichen_server.owners o WHERE o.workspace_id=$1) AS owner_record,
           EXISTS (SELECT 1 FROM yichen_server.owners o JOIN yichen_server.members owner
               ON owner.workspace_id=o.workspace_id AND owner.person_id=o.person_id
               AND owner.status='active' AND owner.role='owner' AND NOT owner.account_managed
               WHERE o.workspace_id=$1) AS owner_principal,
           EXISTS (SELECT 1 FROM yichen_server.members target WHERE target.workspace_id=$1
               AND target.member_id=$3 AND target.status='active') AS target_active,
           EXISTS (SELECT 1 FROM yichen_server.member_devices d WHERE d.workspace_id=$1
               AND d.member_id=$3 AND d.status='allowed' AND d.revoked_at_unix_ms IS NULL) AS target_device,
           EXISTS (SELECT 1 FROM yichen_server.member_device_interactions i WHERE i.workspace_id=$1
               AND i.member_id=$3) AS interaction_record,
           EXISTS (SELECT 1 FROM yichen_server.member_device_interactions i
               JOIN yichen_server.members target ON target.workspace_id=i.workspace_id AND target.member_id=i.member_id
               JOIN yichen_server.member_devices d ON d.workspace_id=i.workspace_id
               AND d.member_id=i.member_id AND d.device_id=i.device_id
               WHERE i.workspace_id=$1 AND i.member_id=$3 AND target.status='active'
               AND d.status='allowed' AND d.revoked_at_unix_ms IS NULL
               AND i.last_successful_interaction_at_unix_ms >= GREATEST(clock.now_unix_ms-$6,0)
               AND i.last_successful_interaction_at_unix_ms <= clock.now_unix_ms) AS target_connected,
           (SELECT MAX(i.last_successful_interaction_at_unix_ms)-clock.now_unix_ms
               FROM yichen_server.member_device_interactions i WHERE i.workspace_id=$1 AND i.member_id=$3) AS interaction_clock_delta_ms
         FROM observed_clock clock
         LEFT JOIN yichen_server.short_sessions s ON s.workspace_id=$1 AND s.session_id=$2
         LEFT JOIN yichen_server.members m ON m.workspace_id=s.workspace_id AND m.member_id=s.member_id
         LEFT JOIN yichen_server.server_roles role ON role.workspace_id=m.workspace_id AND role.role_id=m.primary_role_id
         LEFT JOIN yichen_server.policy_state policy ON policy.workspace_id=s.workspace_id",
        &[&session.workspace_id, &session.session_id, &target, &now, &generation,
            &(yichen_server::WORKSPACE_DISCONNECT_GRACE_MS as i64)],
    );
    let Ok(row) = row else { eprintln!("appearance refusal predicates: read_unavailable"); return; };
    let predicates: Vec<_> = ["session_joined", "session_active", "member_active", "role_present", "policy_current", "ttl_current",
        "seen_after_request", "owner_record", "owner_principal", "target_active", "target_device", "interaction_record", "target_connected"]
        .into_iter().map(|name| (name, row.get::<_, bool>(name))).collect();
    eprintln!("appearance refusal predicates: {predicates:?} request_lag_ms={:?} interaction_clock_delta_ms={:?}",
        row.get::<_, Option<i64>>("request_lag_ms"), row.get::<_, Option<i64>>("interaction_clock_delta_ms"));
}
