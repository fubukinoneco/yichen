use tauri::{AppHandle, Manager};
use yichen_contracts::ServerPixelRoomSessionRequest;
use yichen_server::{PixelRoomPublishedWorld, PostgresPixelRoomStore};
use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::pixel_ai_appearance_cache::AppearanceCache;
use crate::postgres::DesktopPostgresState;

/// Reconcile only cache-accepted selections. The durable marker bridges SQLite
/// publication and the separate create-only PostgreSQL projection transaction.
pub(crate) fn reconcile(cache: &AppearanceCache, store: &PostgresPixelRoomStore,
    session: &ServerPixelRoomSessionRequest, source: &PixelRoomPublishedWorld,
    only_member: Option<&str>, now: u64) -> Result<(), &'static str> {
    let mut failure = None;
    for (scope, member, version, device) in cache.pending_default_placements(Some(&session.workspace_id))? {
        if only_member.is_some_and(|id| id != member) { continue; }
        let result = store.initialize_published_appearance_position(session, &member, &device, source, now)
            .map_err(crate::remote_capability_adapter::map_pixel_room_error)
            .and_then(|_| cache.default_placement_initialized(&scope, &member, &version, &device));
        if let Err(code) = result { failure.get_or_insert(code); }
    }
    failure.map_or(Ok(()), Err)
}

pub(crate) fn maintain(app: &AppHandle, scope: &AuthenticatedInterconnectScope, now: u64)
    -> Result<(), &'static str> {
    let cache = crate::server_pixel_room_appearance::cache_for_profile(&scope.profile)?;
    if cache.pending_default_placements(None)?.is_empty() { return Ok(()); }
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope)?;
    let postgres = app.state::<DesktopPostgresState>();
    let license = postgres.primary_server_public_license()?;
    let client = postgres.try_connect_primary_server_database_if_running_with_license(&identity, &license)?
        .ok_or("workspace.business_unavailable")?;
    let (session, client) = postgres.establish_cached_local_owner_session(&identity, client, &license, now)?;
    let source = crate::personal_pixel_room::publication_provider(app.clone())(&scope.native.owner_person_id)?;
    identity.check_interconnect_scope(scope)?;
    let request = ServerPixelRoomSessionRequest { workspace_id: session.workspace_id,
        session_id: session.session_id, member_id: session.member_id,
        session_policy_generation: session.policy_generation };
    reconcile(&cache, &PostgresPixelRoomStore::new(client), &request, &source.world, None, now)?;
    identity.check_interconnect_scope(scope)
}
