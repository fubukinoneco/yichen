use std::error::Error;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};

use postgres::{Client, GenericClient, Row, Transaction};
use yichen_contracts::{
    IdempotencyContext, IdempotencyResultOrigin, SERVER_CONVERSATION_MAX_PREVIEW_CHARS,
    ServerConversationDirectoryPage, ServerConversationDirectoryRequest,
    ServerConversationGroupCreateRequest, ServerConversationGroupDissolveRequest,
    ServerConversationGroupDissolveResult, ServerConversationGroupSummary,
    ServerConversationGroupsListRequest, ServerConversationGroupsPage, ServerConversationMember,
    ServerConversationMessage, ServerConversationMessagePage, ServerConversationMessageSendRequest,
    ServerConversationMessageSendResult, ServerConversationMessageTarget,
    ServerConversationMessagesRequest, ServerConversationPixelRoomActivity,
    ServerConversationPixelRoomFurnitureId, ServerConversationPixelRoomProjection,
    ServerConversationPresence, ServerConversationPresenceState,
    ServerConversationPresenceUpdateRequest, ServerConversationPresenceUpdateResult,
    ServerConversationPublicHistoryVisibility, ServerConversationReadRequest,
    ServerConversationReadResult, ServerConversationSessionRequest, ServerConversationThreadKind,
    ServerConversationThreadListRequest, ServerConversationThreadMembersPage,
    ServerConversationThreadMembersRequest, ServerConversationThreadPage,
    ServerConversationThreadSummary, ServerRoleKind, WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    WORKSPACE_REMOTE_CAPABILITY_MAX_RESULT_BYTES,
};
use yichen_identity::IdentityCrypto;

#[path = "conversation_framework.rs"]
mod framework;
pub(crate) use framework::begin_framework_capture;
pub use framework::{FrameworkConversationActor, FrameworkConversationIngress};

#[path = "conversation_guest_relay.rs"]
mod guest_relay;

#[path = "conversation_groups.rs"]
mod groups;
pub use groups::ServerConversationGroupAuthority;

#[path = "conversation_receipts.rs"]
mod receipts;

#[path = "conversation_kernel.rs"]
mod kernel;
use kernel::*;

#[path = "conversation_personal.rs"]
mod personal;
pub use personal::*;

#[path = "conversation_sessions.rs"]
mod sessions;
pub use sessions::ConversationSessionMutationOutcome;

#[path = "conversation_content.rs"]
mod content;
#[path = "conversation_publication.rs"]
mod publication;
pub use publication::{ConversationMessagePart, ConversationMessageParts};
#[path = "conversation_files.rs"]
mod files;
#[path = "conversation_direct_ai_admission.rs"]
mod direct_ai_admission;
pub use direct_ai_admission::{DirectAiTarget,DirectAiReadiness};
#[path = "conversation_display_cache.rs"]
mod display_cache;
pub use display_cache::*;

const MAX_REMOTE_CAPABILITY_REPLAYS_PER_MEMBER: i64 = 4_096;
const REMOTE_CAPABILITY_REPLAY_PRUNE_BATCH: i64 = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConversationMemberContext {
    workspace_id: String,
    member_id: String,
    display_name: String,
    role_id: String,
    role_label: String,
    role_kind: ServerRoleKind,
}

#[derive(Clone, Debug)]
struct ThreadRecord {
    thread_id: String,
    kind: ServerConversationThreadKind,
    direct_member_low_id: Option<String>,
    direct_member_high_id: Option<String>,
    latest_thread_sequence: u64,
    public_history_visibility: Option<ServerConversationPublicHistoryVisibility>,
    group_display_name: Option<String>,
}

pub struct PostgresConversationStore {
    clients: Vec<Mutex<Client>>,
    next_client: AtomicUsize,
    crypto: IdentityCrypto,
    direct_ai_availability: Option<Arc<dyn Fn(&DirectAiTarget)->DirectAiReadiness+Send+Sync>>,
}

impl PostgresConversationStore {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self::with_additional_clients(client, std::iter::empty())
    }

    #[must_use]
    pub fn with_additional_clients(
        client: Client,
        additional_clients: impl IntoIterator<Item = Client>,
    ) -> Self {
        let clients = std::iter::once(client)
            .chain(additional_clients)
            .map(Mutex::new)
            .collect();
        Self {
            clients,
            next_client: AtomicUsize::new(0),
            crypto: IdentityCrypto::new(),
            direct_ai_availability: None,
        }
    }

    #[must_use]
    pub fn with_direct_ai_availability(mut self,check:Arc<dyn Fn(&DirectAiTarget)->DirectAiReadiness+Send+Sync>)->Self {
        self.direct_ai_availability=Some(check);self
    }

    /// This is a non-blocking cache check, not a database probe.
    pub fn has_usable_client(&self) -> bool {
        self.clients.iter().any(|client| match client.try_lock() {
            Ok(client) => !client.is_closed(),
            Err(std::sync::TryLockError::WouldBlock) => true,
            Err(std::sync::TryLockError::Poisoned(_)) => false,
        })
    }

    pub fn into_client(self) -> Result<Client, ServerConversationError> {
        self.clients
            .into_iter()
            .next()
            .ok_or_else(|| ServerConversationError::new(ServerConversationErrorKind::Unavailable))?
            .into_inner()
            .map_err(|_| ServerConversationError::new(ServerConversationErrorKind::Unavailable))
    }

    pub fn directory(
        &self,
        request: &ServerConversationDirectoryRequest,
    ) -> Result<ServerConversationDirectoryPage, ServerConversationError> {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        let mut client = self.lock_client()?;
        let context =
            load_member_context(&mut *client, &request.session, request.now_unix_ms, false)?;
        let public_history_visibility =
            load_public_history_visibility(&mut *client, &context.workspace_id)?;
        let limit = i64::from(request.limit) + 1;
        let rows = client
            .query(
                "SELECT m.actor_id, m.display_name, m.role_id, m.role_label,
                        cp.presence_state, cp.status_text, cp.updated_at_unix_ms,
                        cp.expires_at_unix_ms, cp.pixel_room_x_per_mille,
                        cp.pixel_room_y_per_mille, cp.pixel_room_activity,
                        cp.pixel_room_furniture_id
                 FROM yichen_server.conversation_actor_profiles m
                 LEFT JOIN yichen_server.conversation_presence cp
                   ON cp.workspace_id = m.workspace_id AND cp.member_id = m.actor_id
                  AND cp.expires_at_unix_ms > $3
                 WHERE m.workspace_id = $1 AND m.enabled
                   AND ($2::character(32) IS NULL OR m.actor_id > $2)
                 ORDER BY m.actor_id ASC
                 LIMIT $4",
                &[
                    &request.session.workspace_id,
                    &request.after_member_id,
                    &to_i64(request.now_unix_ms)?,
                    &limit,
                ],
            )
            .map_err(|_| ServerConversationError::database())?;
        let has_more = rows.len() > request.limit as usize;
        let members = rows
            .into_iter()
            .take(request.limit as usize)
            .map(|row| member_from_row(&row, &context.member_id))
            .collect::<Result<Vec<_>, _>>()?;
        let page = ServerConversationDirectoryPage {
            next_after_member_id: has_more
                .then(|| members.last().map(|member| member.member_id.clone()))
                .flatten(),
            members,
            public_history_visibility,
        };
        page.validate()
            .map_err(|_| ServerConversationError::corrupt())?;
        Ok(page)
    }

    pub fn roster(
        &self, request: &yichen_contracts::ServerConversationRosterRequest,
    ) -> Result<yichen_contracts::ServerConversationRosterPage,ServerConversationError> {
        self.roster_with_audience(request,yichen_contracts::ServerConversationRosterAudience::CurrentProjection)
    }

    /// Selected only by the original authenticated native-host adapter, never by body data.
    pub fn roster_for_local_host(
        &self, request: &yichen_contracts::ServerConversationRosterRequest,
    ) -> Result<yichen_contracts::ServerConversationRosterPage,ServerConversationError> {
        self.roster_with_audience(request,yichen_contracts::ServerConversationRosterAudience::OwnerHistory)
    }

    fn roster_with_audience(
        &self, request: &yichen_contracts::ServerConversationRosterRequest,
        audience: yichen_contracts::ServerConversationRosterAudience,
    ) -> Result<yichen_contracts::ServerConversationRosterPage,ServerConversationError> {
        use yichen_contracts::{ServerConversationRosterAudience,ServerConversationRosterEntry,
            ServerConversationRosterPage,ServerConversationRosterSource,ServerMemberStatus};
        request.validate().map_err(|_| ServerConversationError::invalid())?;
        let mut client = self.lock_client()?;
        let mut tx = client.build_transaction().read_only(true)
            .isolation_level(postgres::IsolationLevel::RepeatableRead).start()
            .map_err(|_| ServerConversationError::database())?;
        tx.batch_execute("SET LOCAL transaction_timeout='5s'; SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s'")
            .map_err(|_| ServerConversationError::database())?;
        let row = tx.query_opt("SELECT server_id,FLOOR(EXTRACT(EPOCH FROM clock_timestamp())*1000)::bigint
            FROM yichen_server.workspaces WHERE workspace_id=$1",&[&request.session.workspace_id])
            .map_err(|_| ServerConversationError::database())?.ok_or_else(ServerConversationError::corrupt)?;
        let server_id: String = row.get(0);
        let source_now = from_i64(row.get(1))?;
        let source_now_i64 = to_i64(source_now)?;
        let context = load_member_context(&mut tx,&request.session,source_now,false)?;
        let owner_history = audience == ServerConversationRosterAudience::OwnerHistory;
        let rows = tx.query(
            "WITH interactions AS MATERIALIZED (
                SELECT i.member_id,MAX(i.last_successful_interaction_at_unix_ms) AS last_contact
                FROM yichen_server.member_device_interactions i
                JOIN yichen_server.member_devices d ON d.workspace_id=i.workspace_id
                    AND d.member_id=i.member_id AND d.device_id=i.device_id
                JOIN yichen_server.members m ON m.workspace_id=i.workspace_id AND m.member_id=i.member_id
                WHERE i.workspace_id=$1 AND m.status='active' AND d.status='allowed'
                    AND d.revoked_at_unix_ms IS NULL AND i.last_successful_interaction_at_unix_ms>0
                    AND i.last_successful_interaction_at_unix_ms<=$5 GROUP BY i.member_id
             ), actors AS (
                SELECT m.member_id AS actor_id,m.display_name,'member'::text AS kind,
                    m.member_id::text AS related_member_id,m.status::text AS member_status,
                    NULL::text AS source_workspace_id,NULL::text AS person_id,NULL::text AS device_id,
                    NULL::text AS profile_revision,m.status='active' AS enabled,i.last_contact
                FROM yichen_server.members m LEFT JOIN interactions i ON i.member_id=m.member_id
                WHERE m.workspace_id=$1 AND ($2 OR m.status='active')
                UNION ALL
                SELECT g.actor_id,g.display_name,'guest_ai',g.owner_member_id::text,m.status::text,
                    g.source_workspace_id::text,NULL,NULL,NULL,g.enabled AND m.status='active',i.last_contact
                FROM yichen_server.conversation_guest_ai g
                JOIN yichen_server.members m ON m.workspace_id=g.workspace_id AND m.member_id=g.owner_member_id
                LEFT JOIN interactions i ON i.member_id=g.owner_member_id
                WHERE g.workspace_id=$1 AND ($2 OR (g.enabled AND m.status='active'))
                UNION ALL
                SELECT a.actor_id,p.display_name,'native_software',NULL,NULL,a.native_source_workspace_id,
                    a.native_person_id::text,a.native_device_id::text,p.profile_revision,
                    p.accepting AND c.pdi_server_exposed,NULL::bigint
                FROM yichen_server.conversation_actors a
                JOIN yichen_server.conversation_scopes s ON s.workspace_id=a.workspace_id AND s.scope_kind='server'
                JOIN yichen_server.conversation_native_profiles p ON p.workspace_id=a.workspace_id AND p.actor_id=a.actor_id
                JOIN yichen_server.conversation_settings c ON c.workspace_id=a.workspace_id
                WHERE a.workspace_id=$1 AND a.actor_kind='ai' AND a.member_id IS NULL
                    AND a.native_principal_id=a.actor_id AND ($2 OR (p.accepting AND c.pdi_server_exposed))
                UNION ALL
                SELECT f.actor_id,f.display_name,'host_framework',NULL,NULL,NULL,NULL,NULL,
                    f.profile_revision::text,e.enabled,NULL::bigint
                FROM yichen_server.framework_connector f
                JOIN yichen_server.workspace_content_exports e ON e.workspace_id=f.workspace_id AND e.content_id='server.beichen_chat'
                WHERE f.workspace_id=$1 AND f.actor_id IS NOT NULL AND ($2 OR e.enabled)
             ) SELECT actor_id,display_name,kind,related_member_id,member_status,source_workspace_id,
                 person_id,device_id,profile_revision,enabled,last_contact
             FROM actors WHERE ($3::character(32) IS NULL OR actor_id>$3) ORDER BY actor_id LIMIT $4",
            &[&context.workspace_id,&owner_history,&request.after_actor_id,&(i64::from(request.limit)+1),&source_now_i64],
        ).map_err(|_| ServerConversationError::database())?;
        let has_more = rows.len()>request.limit as usize;
        let mut entries = Vec::new();
        for row in rows.into_iter().take(request.limit as usize) {
            let actor_id: String = row.get(0);
            let required = |index:usize| row.get::<_,Option<String>>(index).ok_or_else(ServerConversationError::corrupt);
            let source = match row.get::<_,String>(2).as_str() {
                "member" => ServerConversationRosterSource::Member {member_id:required(3)?,status:match required(4)?.as_str() {
                    "active" => ServerMemberStatus::Active,"suspended" => ServerMemberStatus::Suspended,
                    "removed" => ServerMemberStatus::Removed,_ => return Err(ServerConversationError::corrupt()),
                }},
                "guest_ai" => ServerConversationRosterSource::GuestAi {owner_member_id:required(3)?,
                    source_workspace_id:required(5)?,enabled:row.get(9)},
                "native_software" => ServerConversationRosterSource::NativeSoftware {
                    source_ref:yichen_contracts::PdiSoftwareSourceRefV1 {person_id:required(6)?,device_id:required(7)?,
                        source_workspace_id:required(5)?,software_id:"beichen".to_owned()},
                    accepting:row.get(9),profile_revision:required(8)?,
                },
                "host_framework" => ServerConversationRosterSource::HostFramework {enabled:row.get(9),profile_revision:required(8)?},
                _ => return Err(ServerConversationError::corrupt()),
            };
            let connection = row.get::<_,Option<i64>>(10).map(|last| {
                let last = from_i64(last)?;
                Ok::<_,ServerConversationError>(yichen_contracts::PdiSourceConnectionObservationV1 {
                    connection_state:if crate::workspace_liveness::workspace_connection_is_live(last,source_now) {
                        yichen_contracts::PdiSourceConnectionStateV1::Connected
                    } else {yichen_contracts::PdiSourceConnectionStateV1::Disconnected},
                    last_authenticated_contact_at_unix_ms:last,
                    connected_until_unix_ms:last.checked_add(crate::workspace_liveness::WORKSPACE_DISCONNECT_GRACE_MS)
                        .ok_or_else(ServerConversationError::corrupt)?,source_now_unix_ms:source_now,
                })
            }).transpose()?;
            entries.push(ServerConversationRosterEntry {is_self:actor_id==context.member_id,actor_id,
                display_name:row.get(1),connection,source});
        }
        let result = ServerConversationRosterPage {version:1,server_id,workspace_id:context.workspace_id,audience,
            source_now_unix_ms:source_now,next_after_actor_id:has_more.then(||entries.last().map(|entry|entry.actor_id.clone())).flatten(),entries};
        result.validate().map_err(|_| ServerConversationError::corrupt())?;
        tx.commit().map_err(|_| ServerConversationError::database())?;
        Ok(result)
    }

    pub fn list_threads(
        &self,
        request: &ServerConversationThreadListRequest,
    ) -> Result<ServerConversationThreadPage, ServerConversationError> {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let context = load_member_context(
            &mut transaction,
            &request.session,
            request.now_unix_ms,
            false,
        )?;
        ensure_public_thread(
            &self.crypto,
            &mut transaction,
            &context.workspace_id,
            request.now_unix_ms,
        )?;
        let public_history_visibility =
            load_public_history_visibility(&mut transaction, &context.workspace_id)?;
        let public_room_visible = match public_history_visibility {
            ServerConversationPublicHistoryVisibility::AllActiveMembers => true,
        };
        let snapshot_workspace_event_sequence =
            lock_workspace_event_sequence(&mut transaction, &context.workspace_id)?;
        if request
            .snapshot_workspace_event_sequence
            .is_some_and(|snapshot| snapshot != snapshot_workspace_event_sequence)
        {
            return Err(ServerConversationError::new(
                ServerConversationErrorKind::StaleSnapshot,
            ));
        }
        let limit = i64::from(request.limit) + 1;
        let cursor_event = request
            .before_workspace_event_sequence
            .map(to_i64)
            .transpose()?;
        let rows = transaction
            .query(
                "SELECT t.thread_id, t.thread_kind, t.direct_member_low_id,
                        t.direct_member_high_id, t.latest_thread_sequence,
                        t.latest_workspace_event_sequence, t.updated_at_unix_ms,
                        COALESCE(rc.last_read_thread_sequence, 0),
                        peer.actor_id, peer.display_name, peer.role_id,
                        peer.role_label,
                        COALESCE(last_message.body_text, ''), group_info.display_name
                 FROM yichen_server.conversation_threads t
                 LEFT JOIN yichen_server.conversation_groups group_info
                   ON group_info.workspace_id = t.workspace_id AND group_info.thread_id = t.thread_id
                 LEFT JOIN yichen_server.conversation_read_cursors rc
                   ON rc.workspace_id = t.workspace_id AND rc.thread_id = t.thread_id
                  AND rc.member_id = $2
                 LEFT JOIN yichen_server.conversation_actor_profiles peer
                   ON peer.workspace_id = t.workspace_id
                  AND peer.actor_id = CASE
                    WHEN t.direct_member_low_id = $2 THEN t.direct_member_high_id
                    WHEN t.direct_member_high_id = $2 THEN t.direct_member_low_id
                    ELSE NULL
                  END
                 LEFT JOIN LATERAL (
                    SELECT body_text
                    FROM yichen_server.conversation_messages message
                    WHERE message.thread_id = t.thread_id
                    ORDER BY message.thread_sequence DESC
                    LIMIT 1
                 ) last_message ON true
                 WHERE t.workspace_id = $1
                   AND ((t.thread_kind = 'public_room' AND $5)
                        OR t.direct_member_low_id = $2 OR t.direct_member_high_id = $2
                        OR (t.thread_kind = 'group' AND group_info.dissolved_at_unix_ms IS NULL
                            AND EXISTS (SELECT 1 FROM yichen_server.conversation_group_members gm
                                WHERE gm.workspace_id = t.workspace_id AND gm.thread_id = t.thread_id
                                  AND gm.actor_id = $2)))
                   AND ($3::bigint IS NULL
                        OR t.latest_workspace_event_sequence < $3
                        OR (t.latest_workspace_event_sequence = $3 AND t.thread_id > $4))
                 ORDER BY t.latest_workspace_event_sequence DESC, t.thread_id ASC
                 LIMIT $6",
                &[
                    &context.workspace_id,
                    &context.member_id,
                    &cursor_event,
                    &request.before_thread_id,
                    &public_room_visible,
                    &limit,
                ],
            )
            .map_err(|_| ServerConversationError::database())?;
        let has_more = rows.len() > request.limit as usize;
        let threads = rows
            .into_iter()
            .take(request.limit as usize)
            .map(thread_summary_from_row)
            .collect::<Result<Vec<_>, _>>()?;
        transaction
            .commit()
            .map_err(|_| ServerConversationError::database())?;
        let next = if has_more {
            threads.last().map(|thread| {
                (
                    thread.latest_workspace_event_sequence,
                    thread.thread_id.clone(),
                )
            })
        } else {
            None
        };
        let page = ServerConversationThreadPage {
            snapshot_workspace_event_sequence,
            next_before_workspace_event_sequence: next.as_ref().map(|value| value.0),
            next_before_thread_id: next.map(|value| value.1),
            threads,
        };
        page.validate()
            .map_err(|_| ServerConversationError::corrupt())?;
        Ok(page)
    }

    pub fn messages(
        &self,
        request: &ServerConversationMessagesRequest,
    ) -> Result<ServerConversationMessagePage, ServerConversationError> {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let (_, page) = Self::admitted_messages(&mut transaction, request)?;
        transaction.commit().map_err(|_| ServerConversationError::database())?;
        Ok(page)
    }

    fn admitted_messages(
        transaction: &mut Transaction<'_>,
        request: &ServerConversationMessagesRequest,
    ) -> Result<(String, ServerConversationMessagePage), ServerConversationError> {
        let context = load_member_context(
            transaction,
            &request.session,
            request.now_unix_ms,
            true,
        )?;
        let thread = load_thread_for_member(
            transaction,
            &context.workspace_id,
            &request.thread_id,
            &context.member_id,
            false,
        )?;
        let minimum_visible_thread_sequence = to_i64(minimum_visible_thread_sequence(&thread)?)?;
        let before = request.before_thread_sequence.map(to_i64).transpose()?;
        let limit = i64::from(request.limit) + 1;
        let rows = transaction
            .query(
                "SELECT message_id, thread_id, author_member_id, author_display_name,
                        author_role_id, author_role_label, author_role_kind,
                        reply_to_message_id, body_text,
                        thread_sequence, workspace_event_sequence, created_at_unix_ms
                 FROM yichen_server.conversation_messages
                 WHERE workspace_id = $1 AND thread_id = $2
                   AND ($3::bigint IS NULL OR thread_sequence < $3)
                   AND thread_sequence >= $4
                 ORDER BY thread_sequence DESC
                 LIMIT $5",
                &[
                    &context.workspace_id,
                    &request.thread_id,
                    &before,
                    &minimum_visible_thread_sequence,
                    &limit,
                ],
            )
            .map_err(|_| ServerConversationError::database())?;
        let has_more = rows.len() > request.limit as usize;
        let mut messages = rows
            .into_iter()
            .take(request.limit as usize)
            .map(|row| message_from_row(&row))
            .collect::<Result<Vec<_>, _>>()?;
        messages.reverse();
        let page = ServerConversationMessagePage {
            thread_id: request.thread_id.clone(),
            next_before_thread_sequence: has_more
                .then(|| messages.first().map(|message| message.thread_sequence))
                .flatten(),
            messages,
        };
        page.validate()
            .map_err(|_| ServerConversationError::corrupt())?;
        Ok((context.workspace_id, page))
    }

    pub fn live_poll(
        &self,
        session: &ServerConversationSessionRequest,
        thread_id: &str,
        epoch: &str,
        now_unix_ms: u64,
    ) -> Result<yichen_contracts::ConversationLivePollResult, ServerConversationError> {
        if !crate::live_conversation::valid_live_epoch(epoch) {
            return Err(ServerConversationError::invalid());
        }
        let started = std::time::Instant::now();
        let workspace_id = {
            let mut client = self.lock_client()?;
            let context = load_member_context(&mut *client, session, now_unix_ms, false)?;
            load_thread_for_member(
                &mut *client,
                &context.workspace_id,
                thread_id,
                &context.member_id,
                false,
            )?;
            context.workspace_id
        };
        let result = crate::live_conversation::poll_live_body(
            &workspace_id,
            thread_id,
            epoch,
            std::time::Duration::from_secs(6),
        )
        .map_err(|_| ServerConversationError::new(ServerConversationErrorKind::Unavailable))?;
        let current_now = now_unix_ms
            .saturating_add(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
        let mut client = self.lock_client()?;
        let context = load_member_context(&mut *client, session, current_now, false)?;
        load_thread_for_member(
            &mut *client,
            &context.workspace_id,
            thread_id,
            &context.member_id,
            false,
        )?;
        Ok(result)
    }

    pub fn send_idempotent(
        &self,
        request: &ServerConversationMessageSendRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<
        (ServerConversationMessageSendResult, IdempotencyResultOrigin),
        ServerConversationError,
    > {
        self.send_idempotent_with_author(request,idempotency,replay_expires_at_unix_ms,None,|| Ok(()))
    }

    pub fn send_idempotent_native<A: PersonalConversationAdmission>(
        &self, request: &ServerConversationMessageSendRequest, idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64, author: &PdiConversationNativeAuthor, admission: &A,
    ) -> Result<(ServerConversationMessageSendResult,IdempotencyResultOrigin),ServerConversationError> {
        self.send_idempotent_with_author(request,idempotency,replay_expires_at_unix_ms,Some(author),
            || admission.enter(author.principal()))
    }

    fn send_idempotent_with_author<G>(
        &self, request: &ServerConversationMessageSendRequest, idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64, native_author: Option<&PdiConversationNativeAuthor>,
        commit_fence: impl FnOnce() -> Result<G,ServerConversationError>,
    ) -> Result<(ServerConversationMessageSendResult,IdempotencyResultOrigin),ServerConversationError> {
        self.send_idempotent_with_files(request,idempotency,replay_expires_at_unix_ms,native_author,commit_fence,None)
    }

    fn send_idempotent_with_files<G>(
        &self, request: &ServerConversationMessageSendRequest, idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64, native_author: Option<&PdiConversationNativeAuthor>,
        commit_fence: impl FnOnce() -> Result<G,ServerConversationError>,
        files: Option<&[yichen_contracts::ConversationFileAttachmentV1]>,
    ) -> Result<(ServerConversationMessageSendResult,IdempotencyResultOrigin),ServerConversationError> {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        validate_idempotency(
            idempotency,
            &request.mutation_id,
            request.created_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        lock_mutation(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context = load_member_context(
            &mut transaction,
            &request.session,
            request.created_at_unix_ms,
            true,
        )?;
        let explicit_direct = matches!(request.target, ServerConversationMessageTarget::DirectThread { .. });
        if explicit_direct {
            sessions::require_server_source(&mut transaction, &request.session, request.created_at_unix_ms)?;
        }
        prune_replays(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            idempotency,
            request.created_at_unix_ms,
        )?;
        if let Some(result_json) = load_replay(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            idempotency,
        )? {
            let result: ServerConversationMessageSendResult = serde_json::from_str(&result_json)
                .map_err(|_| ServerConversationError::corrupt())?;
            result
                .validate()
                .map_err(|_| ServerConversationError::corrupt())?;
            let _guard = commit_fence()?;
            transaction
                .commit()
                .map_err(|_| ServerConversationError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        ensure_replay_capacity(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            request.created_at_unix_ms,
        )?;
        let thread = resolve_send_thread(
            &self.crypto,
            &mut transaction,
            &context,
            &request.target,
            request.created_at_unix_ms,
        )?;
        if files.is_some(){self::files::reject_ai_file_target(&mut transaction,&context.workspace_id,&thread,&context.member_id)?;}
        self.check_direct_ai_send(&mut transaction,&context.workspace_id,&thread,&context.member_id)?;
        if let Some(reply_to) = &request.reply_to_message_id {
            ensure_reply_in_thread(&mut transaction, &thread.thread_id, reply_to)?;
        }
        let native_origin = native_author.map(|author| author.validate_current(&mut transaction,&request.session,request.created_at_unix_ms)).transpose()?;
        let message = insert_thread_message_with_origin(
            &self.crypto,
            &mut transaction,
            &context,
            &thread,
            request.reply_to_message_id.clone(),
            request.body_text.clone(),
            request.created_at_unix_ms,
            native_origin.as_deref(),
        )?;
        if let Some(files)=files {
            self::files::pin_files(&mut transaction,&context.workspace_id,&context.member_id,&thread.thread_id,
                &message.message_id,&yichen_contracts::ConversationMediaPublicationV1::Human {mutation_id:request.mutation_id.clone()},files)?;
        }
        // Sending proves delivery of this message, not reading earlier messages.
        let last_read: i64 = transaction
            .query_one(
                "SELECT COALESCE((
                    SELECT last_read_thread_sequence
                    FROM yichen_server.conversation_read_cursors
                    WHERE workspace_id = $1 AND thread_id = $2 AND member_id = $3
                ), 0)",
                &[&context.workspace_id, &thread.thread_id, &context.member_id],
            )
            .map_err(|_| ServerConversationError::database())?
            .get(0);
        let summary = summary_after_send(
            &mut transaction,
            &thread,
            &context,
            &message,
            from_i64(last_read)?,
        )?;
        let result = ServerConversationMessageSendResult {
            thread: summary,
            message,
        };
        result
            .validate()
            .map_err(|_| ServerConversationError::corrupt())?;
        insert_replay(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            idempotency,
            &serde_json::to_string(&result).map_err(|_| ServerConversationError::corrupt())?,
            request.created_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let _guard = commit_fence()?;
        transaction
            .commit()
            .map_err(|_| ServerConversationError::database())?;
        crate::live_conversation::publish_committed_body(
            &context.workspace_id,
            yichen_contracts::ConversationLiveBody {
                sequence: result.message.workspace_event_sequence,
                channel: yichen_contracts::BeichenActivityChannel::ServerFramework,
                workspace_id: context.workspace_id.clone(),
                conversation_id: result.message.thread_id.clone(),
                message_id: result.message.message_id.clone(),
                author_id: result.message.author_member_id.clone(),
                role: "user".to_owned(),
                text: result.message.body_text.chars().take(8192).collect(),
            },
        );
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    pub fn mark_read_idempotent(
        &self,
        request: &ServerConversationReadRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<(ServerConversationReadResult, IdempotencyResultOrigin), ServerConversationError>
    {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        validate_idempotency(
            idempotency,
            &request.mutation_id,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        lock_mutation(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context = load_member_context(
            &mut transaction,
            &request.session,
            request.updated_at_unix_ms,
            true,
        )?;
        prune_replays(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            idempotency,
            request.updated_at_unix_ms,
        )?;
        if let Some(result_json) = load_replay(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            idempotency,
        )? {
            let result: ServerConversationReadResult = serde_json::from_str(&result_json)
                .map_err(|_| ServerConversationError::corrupt())?;
            result
                .validate()
                .map_err(|_| ServerConversationError::corrupt())?;
            transaction
                .commit()
                .map_err(|_| ServerConversationError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        ensure_replay_capacity(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            request.updated_at_unix_ms,
        )?;
        let thread = load_thread_for_member(
            &mut transaction,
            &context.workspace_id,
            &request.thread_id,
            &context.member_id,
            true,
        )?;
        if request.last_read_thread_sequence > thread.latest_thread_sequence {
            return Err(ServerConversationError::invalid());
        }
        let last_read = upsert_read_cursor(
            &mut transaction,
            &context.workspace_id,
            &request.thread_id,
            &context.member_id,
            request.last_read_thread_sequence,
            request.updated_at_unix_ms,
        )?;
        let result = ServerConversationReadResult {
            thread_id: request.thread_id.clone(),
            last_read_thread_sequence: last_read,
        };
        result
            .validate()
            .map_err(|_| ServerConversationError::corrupt())?;
        insert_replay(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            idempotency,
            &serde_json::to_string(&result).map_err(|_| ServerConversationError::corrupt())?,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    pub fn update_presence_idempotent(
        &self,
        request: &ServerConversationPresenceUpdateRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<
        (
            ServerConversationPresenceUpdateResult,
            IdempotencyResultOrigin,
        ),
        ServerConversationError,
    > {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        validate_idempotency(
            idempotency,
            &request.mutation_id,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        lock_mutation(
            &mut transaction,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context = load_member_context(
            &mut transaction,
            &request.session,
            request.updated_at_unix_ms,
            true,
        )?;
        prune_replays(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            idempotency,
            request.updated_at_unix_ms,
        )?;
        if let Some(result_json) = load_replay(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            idempotency,
        )? {
            let result: ServerConversationPresenceUpdateResult = serde_json::from_str(&result_json)
                .map_err(|_| ServerConversationError::corrupt())?;
            result
                .validate()
                .map_err(|_| ServerConversationError::corrupt())?;
            transaction
                .commit()
                .map_err(|_| ServerConversationError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        ensure_replay_capacity(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            request.updated_at_unix_ms,
        )?;
        let presence = if let Some(draft) = &request.presence {
            let expires_at_unix_ms = request
                .updated_at_unix_ms
                .checked_add(draft.ttl_ms)
                .ok_or_else(ServerConversationError::invalid)?;
            let (room_x, room_y, room_activity, room_furniture) =
                pixel_room_projection_columns(draft.pixel_room.as_ref())?;
            transaction
                .execute(
                    "INSERT INTO yichen_server.conversation_presence (
                        workspace_id, member_id, presence_state, status_text,
                        updated_at_unix_ms, expires_at_unix_ms,
                        pixel_room_x_per_mille, pixel_room_y_per_mille,
                        pixel_room_activity, pixel_room_furniture_id
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                     ON CONFLICT (workspace_id, member_id) DO UPDATE
                     SET presence_state = EXCLUDED.presence_state,
                         status_text = EXCLUDED.status_text,
                         updated_at_unix_ms = EXCLUDED.updated_at_unix_ms,
                         expires_at_unix_ms = EXCLUDED.expires_at_unix_ms,
                         pixel_room_x_per_mille = EXCLUDED.pixel_room_x_per_mille,
                         pixel_room_y_per_mille = EXCLUDED.pixel_room_y_per_mille,
                         pixel_room_activity = EXCLUDED.pixel_room_activity,
                         pixel_room_furniture_id = EXCLUDED.pixel_room_furniture_id",
                    &[
                        &context.workspace_id,
                        &context.member_id,
                        &presence_state_as_str(draft.state),
                        &draft.status_text,
                        &to_i64(request.updated_at_unix_ms)?,
                        &to_i64(expires_at_unix_ms)?,
                        &room_x,
                        &room_y,
                        &room_activity,
                        &room_furniture,
                    ],
                )
                .map_err(|_| ServerConversationError::database())?;
            Some(ServerConversationPresence {
                state: draft.state,
                status_text: draft.status_text.clone(),
                pixel_room: draft.pixel_room.clone(),
                updated_at_unix_ms: request.updated_at_unix_ms,
                expires_at_unix_ms,
            })
        } else {
            transaction
                .execute(
                    "DELETE FROM yichen_server.conversation_presence
                     WHERE workspace_id = $1 AND member_id = $2",
                    &[&context.workspace_id, &context.member_id],
                )
                .map_err(|_| ServerConversationError::database())?;
            None
        };
        let result = ServerConversationPresenceUpdateResult {
            member_id: context.member_id.clone(),
            presence,
        };
        result
            .validate()
            .map_err(|_| ServerConversationError::corrupt())?;
        insert_replay(
            &mut transaction,
            &context.workspace_id,
            &context.member_id,
            idempotency,
            &serde_json::to_string(&result).map_err(|_| ServerConversationError::corrupt())?,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    fn lock_client(&self) -> Result<std::sync::MutexGuard<'_, Client>, ServerConversationError> {
        let index = self.next_client.fetch_add(1, Ordering::Relaxed) % self.clients.len();
        self.clients[index]
            .lock()
            .map_err(|_| ServerConversationError::new(ServerConversationErrorKind::Unavailable))
    }
}

fn load_member_context(
    client: &mut impl GenericClient,
    session: &ServerConversationSessionRequest,
    now_unix_ms: u64,
    lock_authorization: bool,
) -> Result<ConversationMemberContext, ServerConversationError> {
    let lock = if lock_authorization {
        " FOR SHARE OF s, m, policy"
    } else {
        ""
    };
    let row = client
        .query_opt(
            &format!(
                "SELECT s.policy_generation, s.state, s.idle_expires_at_unix_ms,
                    s.expires_at_unix_ms, m.status, m.display_name, m.primary_role_id,
                    role.display_name, role.role_kind, policy.policy_generation
             FROM yichen_server.short_sessions s
             JOIN yichen_server.members m
               ON m.workspace_id = s.workspace_id AND m.member_id = s.member_id
             JOIN yichen_server.server_roles role
               ON role.workspace_id = m.workspace_id AND role.role_id = m.primary_role_id
             JOIN yichen_server.policy_state policy ON policy.workspace_id = s.workspace_id
             WHERE s.workspace_id = $1 AND s.session_id = $2 AND s.member_id = $3{lock}"
            ),
            &[
                &session.workspace_id,
                &session.session_id,
                &session.member_id,
            ],
        )
        .map_err(|_| ServerConversationError::database())?
        .ok_or_else(|| ServerConversationError::new(ServerConversationErrorKind::NotFound))?;
    let session_generation = from_i64(row.get(0))?;
    let session_state: String = row.get(1);
    let idle_expires_at = from_i64(row.get(2))?;
    let expires_at = from_i64(row.get(3))?;
    let member_status: String = row.get(4);
    let current_policy_generation = from_i64(row.get(9))?;
    if session_state != "active"
        || member_status != "active"
        || idle_expires_at <= now_unix_ms
        || expires_at <= now_unix_ms
    {
        return Err(ServerConversationError::new(
            ServerConversationErrorKind::AccessDenied,
        ));
    }
    if session_generation != session.session_policy_generation
        || current_policy_generation != session.session_policy_generation
    {
        return Err(ServerConversationError::new(
            ServerConversationErrorKind::StalePolicy,
        ));
    }
    Ok(ConversationMemberContext {
        workspace_id: session.workspace_id.clone(),
        member_id: session.member_id.clone(),
        display_name: row.get(5),
        role_id: row.get(6),
        role_label: row.get(7),
        role_kind: parse_role_kind(row.get::<_, String>(8).as_str())?,
    })
}

fn member_from_row(
    row: &Row,
    current_member_id: &str,
) -> Result<ServerConversationMember, ServerConversationError> {
    let member_id: String = row.get(0);
    let presence_state: Option<String> = row.get(4);
    let presence = presence_state
        .map(|state| {
            Ok(ServerConversationPresence {
                state: parse_presence_state(&state)?,
                status_text: row.get(5),
                updated_at_unix_ms: from_i64(row.get(6))?,
                expires_at_unix_ms: from_i64(row.get(7))?,
                pixel_room: pixel_room_projection_from_row(row)?,
            })
        })
        .transpose()?;
    let member = ServerConversationMember {
        is_self: member_id == current_member_id,
        member_id,
        display_name: row.get(1),
        role_id: row.get(2),
        role_label: row.get(3),
        presence,
    };
    member
        .validate()
        .map_err(|_| ServerConversationError::corrupt())?;
    Ok(member)
}

fn thread_summary_from_row(
    row: Row,
) -> Result<ServerConversationThreadSummary, ServerConversationError> {
    let kind = parse_thread_kind(row.get::<_, String>(1).as_str())?;
    let latest_thread_sequence = from_i64(row.get(4))?;
    let latest_workspace_event_sequence = from_i64(row.get(5))?;
    let last_read = from_i64(row.get(7))?.min(latest_thread_sequence);
    let peer_member_id: Option<String> = row.get(8);
    let peer_display_name: Option<String> = row.get(9);
    let peer_role_id: Option<String> = row.get(10);
    let peer_role_label: Option<String> = row.get(11);
    if kind == ServerConversationThreadKind::Direct
        && (peer_member_id.is_none()
            || peer_display_name.is_none()
            || peer_role_id.is_none()
            || peer_role_label.is_none())
    {
        return Err(ServerConversationError::corrupt());
    }
    let body: String = row.get(12);
    let summary = ServerConversationThreadSummary {
        thread_id: row.get(0),
        kind,
        display_name: match kind {
            ServerConversationThreadKind::PublicRoom => "公共聊天室".to_owned(),
            ServerConversationThreadKind::Group => row
                .get::<_, Option<String>>(13)
                .ok_or_else(ServerConversationError::corrupt)?,
            ServerConversationThreadKind::Direct => peer_display_name.unwrap_or_default(),
        },
        peer_member_id,
        peer_role_id,
        peer_role_label,
        latest_thread_sequence,
        latest_workspace_event_sequence,
        last_read_thread_sequence: last_read,
        unread_count: latest_thread_sequence.saturating_sub(last_read),
        last_message_preview: message_preview(&body),
        updated_at_unix_ms: from_i64(row.get(6))?,
    };
    summary
        .validate()
        .map_err(|_| ServerConversationError::corrupt())?;
    Ok(summary)
}

fn message_from_row(row: &Row) -> Result<ServerConversationMessage, ServerConversationError> {
    let message = ServerConversationMessage {
        message_id: row.get(0),
        thread_id: row.get(1),
        author_member_id: row.get(2),
        author_display_name: row.get(3),
        author_role_id: row.get(4),
        author_role_label: row.get(5),
        author_role_kind: parse_role_kind(row.get::<_, String>(6).as_str())?,
        reply_to_message_id: row.get(7),
        body_text: row.get(8),
        thread_sequence: from_i64(row.get(9))?,
        workspace_event_sequence: from_i64(row.get(10))?,
        created_at_unix_ms: from_i64(row.get(11))?,
    };
    message
        .validate()
        .map_err(|_| ServerConversationError::corrupt())?;
    Ok(message)
}

fn ensure_public_thread(
    crypto: &IdentityCrypto,
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    now_unix_ms: u64,
) -> Result<String, ServerConversationError> {
    let candidate = random_hex::<16>(crypto)?;
    transaction
        .execute(
            "INSERT INTO yichen_server.conversation_threads (
                thread_id, workspace_id, thread_kind, direct_member_low_id,
                direct_member_high_id, created_at_unix_ms, updated_at_unix_ms
             ) VALUES ($1, $2, 'public_room', NULL, NULL, $3, $3)
             ON CONFLICT DO NOTHING",
            &[&candidate, &workspace_id, &to_i64(now_unix_ms)?],
        )
        .map_err(|_| ServerConversationError::database())?;
    transaction
        .query_opt(
            "SELECT thread_id FROM yichen_server.conversation_threads
             WHERE workspace_id = $1 AND thread_kind = 'public_room'",
            &[&workspace_id],
        )
        .map_err(|_| ServerConversationError::database())?
        .map(|row| row.get(0))
        .ok_or_else(ServerConversationError::corrupt)
}

fn resolve_send_thread(
    crypto: &IdentityCrypto,
    transaction: &mut Transaction<'_>,
    context: &ConversationMemberContext,
    target: &ServerConversationMessageTarget,
    now_unix_ms: u64,
) -> Result<ThreadRecord, ServerConversationError> {
    let thread_id = match target {
        ServerConversationMessageTarget::PublicRoom => {
            ensure_public_thread(crypto, transaction, &context.workspace_id, now_unix_ms)?
        }
        ServerConversationMessageTarget::DirectMember { member_id } => {
            if member_id == &context.member_id {
                return Err(ServerConversationError::invalid());
            }
            let profile = transaction
                .query_opt(
                    "SELECT p.enabled, a.actor_kind='ai' AND a.native_principal_id IS NOT NULL
                         AND EXISTS (
                             SELECT 1 FROM yichen_server.conversation_native_profiles n
                             JOIN yichen_server.conversation_settings c ON c.workspace_id=n.workspace_id
                             WHERE n.workspace_id=a.workspace_id AND n.actor_id=a.actor_id
                               AND NOT n.accepting AND c.pdi_server_exposed
                         ) AS known_native_offline
                     FROM yichen_server.conversation_actors a
                     JOIN yichen_server.conversation_actor_profiles p
                       ON p.workspace_id = a.workspace_id AND p.actor_id = a.actor_id
                     WHERE a.workspace_id = $1 AND a.actor_id = $2
                     FOR SHARE OF a",
                    &[&context.workspace_id, member_id],
                )
                .map_err(|_| ServerConversationError::database())?
                .ok_or_else(|| ServerConversationError::new(ServerConversationErrorKind::AccessDenied))?;
            if !profile.get::<_, bool>(0) {
                // A stopped native receiver is not a revoked or unexposed target.
                let kind = if profile.get::<_, bool>(1) {
                    ServerConversationErrorKind::TargetOffline
                } else {
                    ServerConversationErrorKind::AccessDenied
                };
                return Err(ServerConversationError::new(kind));
            }
            ensure_direct_thread(crypto, transaction, &context.workspace_id, &context.member_id, member_id, now_unix_ms)?
        }
        ServerConversationMessageTarget::DirectThread { thread_id } => {
            // The AI delivery owner may lock its registration before the thread.
            // Keep the same lock order for explicit new-send admission.
            sessions::require_managed_send(transaction, &context.workspace_id, &context.member_id, thread_id, true)?;
            thread_id.clone()
        }
        ServerConversationMessageTarget::Group { thread_id } => thread_id.clone(),
    };
    let thread = load_thread_for_member(
        transaction,
        &context.workspace_id,
        &thread_id,
        &context.member_id,
        true,
    )?;
    match target {
        ServerConversationMessageTarget::DirectThread { .. }
            if thread.kind != ServerConversationThreadKind::Direct => Err(ServerConversationError::invalid()),
        ServerConversationMessageTarget::Group { .. }
            if thread.kind != ServerConversationThreadKind::Group => Err(ServerConversationError::invalid()),
        _ => Ok(thread),
    }
}

fn load_thread_for_member(
    client: &mut impl GenericClient,
    workspace_id: &str,
    thread_id: &str,
    member_id: &str,
    for_update: bool,
) -> Result<ThreadRecord, ServerConversationError> {
    find_thread_for_member(client, workspace_id, thread_id, member_id, for_update)?
        .ok_or_else(|| ServerConversationError::new(ServerConversationErrorKind::AccessDenied))
}

fn find_thread_for_member(
    client: &mut impl GenericClient,
    workspace_id: &str,
    thread_id: &str,
    member_id: &str,
    for_update: bool,
) -> Result<Option<ThreadRecord>, ServerConversationError> {
    let suffix = if for_update {
        " FOR UPDATE OF t"
    } else {
        " FOR SHARE OF t"
    };
    let query = format!(
        "SELECT t.thread_id, t.thread_kind, t.direct_member_low_id, t.direct_member_high_id,
                t.latest_thread_sequence, settings.public_history_visibility, group_info.display_name
         FROM yichen_server.conversation_threads t
         LEFT JOIN yichen_server.conversation_groups group_info
           ON group_info.workspace_id = t.workspace_id AND group_info.thread_id = t.thread_id
         LEFT JOIN yichen_server.conversation_settings settings
           ON settings.workspace_id = t.workspace_id
         WHERE t.workspace_id = $1 AND t.thread_id = $2
           AND (t.thread_kind = 'public_room'
                OR t.direct_member_low_id = $3 OR t.direct_member_high_id = $3
                OR (t.thread_kind = 'group' AND group_info.dissolved_at_unix_ms IS NULL
                    AND EXISTS (SELECT 1 FROM yichen_server.conversation_group_members gm
                        WHERE gm.workspace_id = t.workspace_id AND gm.thread_id = t.thread_id
                          AND gm.actor_id = $3))){suffix}"
    );
    let Some(row) = client
        .query_opt(&query, &[&workspace_id, &thread_id, &member_id])
        .map_err(|_| ServerConversationError::database())?
    else {
        return Ok(None);
    };
    let kind = parse_thread_kind(row.get::<_, String>(1).as_str())?;
    let public_history_visibility = if kind == ServerConversationThreadKind::PublicRoom {
        Some(parse_public_history_visibility(
            row.get::<_, Option<String>>(5).as_deref(),
        )?)
    } else {
        None
    };
    Ok(Some(ThreadRecord {
        thread_id: row.get(0),
        kind,
        direct_member_low_id: row.get(2),
        direct_member_high_id: row.get(3),
        latest_thread_sequence: from_i64(row.get(4))?,
        public_history_visibility,
        group_display_name: row.get(6),
    }))
}

fn load_public_history_visibility(
    client: &mut impl GenericClient,
    workspace_id: &str,
) -> Result<ServerConversationPublicHistoryVisibility, ServerConversationError> {
    let value = client
        .query_opt(
            "SELECT public_history_visibility
             FROM yichen_server.conversation_settings
             WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(|_| ServerConversationError::database())?
        .map(|row| row.get::<_, String>(0));
    parse_public_history_visibility(value.as_deref())
}

fn parse_public_history_visibility(
    value: Option<&str>,
) -> Result<ServerConversationPublicHistoryVisibility, ServerConversationError> {
    match value {
        Some("all_active_members") => {
            Ok(ServerConversationPublicHistoryVisibility::AllActiveMembers)
        }
        Some(_) | None => Err(ServerConversationError::corrupt()),
    }
}

fn minimum_visible_thread_sequence(thread: &ThreadRecord) -> Result<u64, ServerConversationError> {
    match (thread.kind, thread.public_history_visibility) {
        (
            ServerConversationThreadKind::PublicRoom,
            Some(ServerConversationPublicHistoryVisibility::AllActiveMembers),
        )
        | (ServerConversationThreadKind::Direct | ServerConversationThreadKind::Group, None) => {
            Ok(1)
        }
        _ => Err(ServerConversationError::corrupt()),
    }
}

fn ensure_reply_in_thread(
    transaction: &mut Transaction<'_>,
    thread_id: &str,
    message_id: &str,
) -> Result<(), ServerConversationError> {
    if transaction
        .query_opt(
            "SELECT 1 FROM yichen_server.conversation_messages
             WHERE thread_id = $1 AND message_id = $2",
            &[&thread_id, &message_id],
        )
        .map_err(|_| ServerConversationError::database())?
        .is_some()
    {
        Ok(())
    } else {
        Err(ServerConversationError::new(
            ServerConversationErrorKind::NotFound,
        ))
    }
}

fn next_workspace_event_sequence(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<u64, ServerConversationError> {
    transaction
        .execute(
            "INSERT INTO yichen_server.conversation_workspace_sequences (
                workspace_id, last_event_sequence
             ) VALUES ($1, 0) ON CONFLICT (workspace_id) DO NOTHING",
            &[&workspace_id],
        )
        .map_err(|_| ServerConversationError::database())?;
    let value: i64 = transaction
        .query_one(
            "UPDATE yichen_server.conversation_workspace_sequences
             SET last_event_sequence = last_event_sequence + 1
             WHERE workspace_id = $1
             RETURNING last_event_sequence",
            &[&workspace_id],
        )
        .map_err(|_| ServerConversationError::database())?
        .get(0);
    from_i64(value)
}

fn lock_workspace_event_sequence(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<u64, ServerConversationError> {
    transaction
        .execute(
            "INSERT INTO yichen_server.conversation_workspace_sequences (
                workspace_id, last_event_sequence
             ) VALUES ($1, 0)
             ON CONFLICT (workspace_id) DO NOTHING",
            &[&workspace_id],
        )
        .map_err(|_| ServerConversationError::database())?;
    let sequence: i64 = transaction
        .query_one(
            "SELECT last_event_sequence
             FROM yichen_server.conversation_workspace_sequences
             WHERE workspace_id = $1
             FOR SHARE",
            &[&workspace_id],
        )
        .map_err(|_| ServerConversationError::database())?
        .get(0);
    from_i64(sequence)
}

fn upsert_read_cursor(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    thread_id: &str,
    member_id: &str,
    sequence: u64,
    updated_at_unix_ms: u64,
) -> Result<u64, ServerConversationError> {
    let value: i64 = transaction
        .query_one(
            "INSERT INTO yichen_server.conversation_read_cursors (
                workspace_id, thread_id, member_id, last_read_thread_sequence,
                updated_at_unix_ms
             ) VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (thread_id, member_id) DO UPDATE
             SET last_read_thread_sequence = GREATEST(
                    yichen_server.conversation_read_cursors.last_read_thread_sequence,
                    EXCLUDED.last_read_thread_sequence
                 ),
                 updated_at_unix_ms = CASE
                    WHEN EXCLUDED.last_read_thread_sequence >=
                         yichen_server.conversation_read_cursors.last_read_thread_sequence
                    THEN EXCLUDED.updated_at_unix_ms
                    ELSE yichen_server.conversation_read_cursors.updated_at_unix_ms
                 END
             RETURNING last_read_thread_sequence",
            &[
                &workspace_id,
                &thread_id,
                &member_id,
                &to_i64(sequence)?,
                &to_i64(updated_at_unix_ms)?,
            ],
        )
        .map_err(|_| ServerConversationError::database())?
        .get(0);
    from_i64(value)
}

fn summary_after_send(
    transaction: &mut Transaction<'_>,
    thread: &ThreadRecord,
    sender: &ConversationMemberContext,
    message: &ServerConversationMessage,
    last_read_thread_sequence: u64,
) -> Result<ServerConversationThreadSummary, ServerConversationError> {
    let peer = if thread.kind == ServerConversationThreadKind::Direct {
        let peer_id =
            if thread.direct_member_low_id.as_deref() == Some(sender.member_id.as_str()) {
                thread.direct_member_high_id.as_deref()
            } else {
                thread.direct_member_low_id.as_deref()
            }
            .ok_or_else(ServerConversationError::corrupt)?;
        let row = transaction
            .query_opt(
                "SELECT actor_id, display_name, role_id, role_label
                 FROM yichen_server.conversation_actor_profiles
                 WHERE workspace_id = $1 AND actor_id = $2",
                &[&sender.workspace_id, &peer_id],
            )
            .map_err(|_| ServerConversationError::database())?
            .ok_or_else(ServerConversationError::corrupt)?;
        Some((row.get(0), row.get(1), row.get(2), row.get(3)))
    } else {
        None
    };
    let (peer_member_id, display_name, peer_role_id, peer_role_label) = match peer {
        Some((member_id, display_name, role_id, role_label)) => (
            Some(member_id),
            display_name,
            Some(role_id),
            Some(role_label),
        ),
        None => (
            None,
            thread
                .group_display_name
                .clone()
                .unwrap_or_else(|| "公共聊天室".to_owned()),
            None,
            None,
        ),
    };
    Ok(ServerConversationThreadSummary {
        thread_id: thread.thread_id.clone(),
        kind: thread.kind,
        display_name,
        peer_member_id,
        peer_role_id,
        peer_role_label,
        latest_thread_sequence: message.thread_sequence,
        latest_workspace_event_sequence: message.workspace_event_sequence,
        last_read_thread_sequence: last_read_thread_sequence.min(message.thread_sequence),
        unread_count: message
            .thread_sequence
            .saturating_sub(last_read_thread_sequence),
        last_message_preview: message_preview(&message.body_text),
        updated_at_unix_ms: message.created_at_unix_ms,
    })
}

fn validate_idempotency(
    idempotency: &IdempotencyContext,
    mutation_id: &str,
    now_unix_ms: u64,
    expires_at_unix_ms: u64,
) -> Result<(), ServerConversationError> {
    idempotency
        .validate()
        .map_err(|_| ServerConversationError::invalid())?;
    if idempotency.scope != WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION
        || idempotency.key != mutation_id
        || expires_at_unix_ms <= now_unix_ms
    {
        return Err(ServerConversationError::invalid());
    }
    Ok(())
}

fn lock_mutation(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    member_id: &str,
    idempotency: &IdempotencyContext,
) -> Result<(), ServerConversationError> {
    let identity = format!("{workspace_id}:{member_id}:{}", idempotency.key);
    transaction
        .query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&identity],
        )
        .map_err(|_| ServerConversationError::database())?;
    Ok(())
}

fn prune_replays(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    member_id: &str,
    idempotency: &IdempotencyContext,
    now_unix_ms: u64,
) -> Result<(), ServerConversationError> {
    let capacity_lock =
        crate::replay::capacity_lock_identity(workspace_id, member_id, &idempotency.scope);
    transaction
        .query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&capacity_lock],
        )
        .map_err(|_| ServerConversationError::database())?;
    transaction
        .execute(
            "DELETE FROM yichen_server.remote_capability_replays
             WHERE workspace_id = $1 AND member_id = $2 AND idempotency_key = $3
               AND expires_at_unix_ms <= $4",
            &[
                &workspace_id,
                &member_id,
                &idempotency.key,
                &to_i64(now_unix_ms)?,
            ],
        )
        .map_err(|_| ServerConversationError::database())?;
    transaction
        .execute(
            "DELETE FROM yichen_server.remote_capability_replays
             WHERE ctid IN (
                SELECT ctid FROM yichen_server.remote_capability_replays
                WHERE expires_at_unix_ms <= $1
                ORDER BY expires_at_unix_ms ASC
                LIMIT $2
             )",
            &[&to_i64(now_unix_ms)?, &REMOTE_CAPABILITY_REPLAY_PRUNE_BATCH],
        )
        .map_err(|_| ServerConversationError::database())?;
    Ok(())
}

fn load_replay(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    member_id: &str,
    idempotency: &IdempotencyContext,
) -> Result<Option<String>, ServerConversationError> {
    let row = transaction
        .query_opt(
            "SELECT result_json, request_fingerprint, operation
             FROM yichen_server.remote_capability_replays
             WHERE workspace_id = $1 AND member_id = $2 AND idempotency_key = $3",
            &[&workspace_id, &member_id, &idempotency.key],
        )
        .map_err(|_| ServerConversationError::database())?;
    let Some(row) = row else {
        return Ok(None);
    };
    let fingerprint: String = row.get(1);
    let operation: String = row.get(2);
    if fingerprint != idempotency.request_fingerprint || operation != idempotency.scope {
        return Err(ServerConversationError::new(
            ServerConversationErrorKind::IdempotencyConflict,
        ));
    }
    Ok(Some(row.get(0)))
}

fn ensure_replay_capacity(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    member_id: &str,
    now_unix_ms: u64,
) -> Result<(), ServerConversationError> {
    let count: i64 = transaction
        .query_one(
            "SELECT count(*) FROM yichen_server.remote_capability_replays
             WHERE workspace_id = $1 AND member_id = $2 AND expires_at_unix_ms > $3
               AND operation = $4",
            &[
                &workspace_id,
                &member_id,
                &to_i64(now_unix_ms)?,
                &WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
            ],
        )
        .map_err(|_| ServerConversationError::database())?
        .get(0);
    if count >= MAX_REMOTE_CAPABILITY_REPLAYS_PER_MEMBER {
        Err(ServerConversationError::new(
            ServerConversationErrorKind::IdempotencyCapacityReached,
        ))
    } else {
        Ok(())
    }
}

fn insert_replay(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    member_id: &str,
    idempotency: &IdempotencyContext,
    result_json: &str,
    created_at_unix_ms: u64,
    expires_at_unix_ms: u64,
) -> Result<(), ServerConversationError> {
    if result_json.len() > WORKSPACE_REMOTE_CAPABILITY_MAX_RESULT_BYTES {
        return Err(ServerConversationError::invalid());
    }
    transaction
        .execute(
            "INSERT INTO yichen_server.remote_capability_replays (
                workspace_id, member_id, idempotency_key, request_fingerprint,
                operation, result_json, created_at_unix_ms, expires_at_unix_ms
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            &[
                &workspace_id,
                &member_id,
                &idempotency.key,
                &idempotency.request_fingerprint,
                &idempotency.scope,
                &result_json,
                &to_i64(created_at_unix_ms)?,
                &to_i64(expires_at_unix_ms)?,
            ],
        )
        .map_err(|_| ServerConversationError::database())?;
    Ok(())
}

fn normalized_member_pair<'a>(
    left: &'a str,
    right: &'a str,
) -> Result<(&'a str, &'a str), ServerConversationError> {
    if left == right {
        return Err(ServerConversationError::invalid());
    }
    Ok(if left < right {
        (left, right)
    } else {
        (right, left)
    })
}

fn insert_thread_message(
    crypto: &IdentityCrypto,
    transaction: &mut Transaction<'_>,
    context: &ConversationMemberContext,
    thread: &ThreadRecord,
    reply_to_message_id: Option<String>,
    body_text: String,
    created_at_unix_ms: u64,
) -> Result<ServerConversationMessage, ServerConversationError> {
    insert_thread_message_with_origin(crypto,transaction,context,thread,reply_to_message_id,body_text,created_at_unix_ms,None)
}

#[allow(clippy::too_many_arguments)]
fn insert_thread_message_with_origin(
    crypto: &IdentityCrypto, transaction: &mut Transaction<'_>, context: &ConversationMemberContext,
    thread: &ThreadRecord, reply_to_message_id: Option<String>, body_text: String, created_at_unix_ms: u64,
    native_origin: Option<&str>,
) -> Result<ServerConversationMessage, ServerConversationError> {
    let row = transaction.query_opt(
        "SELECT actor_kind FROM yichen_server.conversation_actors WHERE workspace_id=$1 AND actor_id=$2",
        &[&context.workspace_id, &context.member_id],
    ).map_err(|_| ServerConversationError::database())?
        .ok_or_else(ServerConversationError::corrupt)?;
    insert_conversation_message_with_origin(crypto, transaction, ConversationAuthorSnapshot {
        scope_id: context.workspace_id.clone(), actor_id: context.member_id.clone(),
        kind: row.get(0), display_name: context.display_name.clone(),
        role: Some(ConversationRoleSnapshot { id: context.role_id.clone(),
            label: context.role_label.clone(), kind: context.role_kind }),
        native_principal_id: None, source_device_id: None, source_workspace_id: None,
        avatar_data_url: None,
    }, thread, reply_to_message_id, body_text, created_at_unix_ms,native_origin)?.into_server()
}

fn message_preview(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(SERVER_CONVERSATION_MAX_PREVIEW_CHARS)
        .collect()
}

const fn presence_state_as_str(value: ServerConversationPresenceState) -> &'static str {
    match value {
        ServerConversationPresenceState::Available => "available",
        ServerConversationPresenceState::Focusing => "focusing",
        ServerConversationPresenceState::Busy => "busy",
        ServerConversationPresenceState::Away => "away",
    }
}

type PixelRoomProjectionColumns = (
    Option<i16>,
    Option<i16>,
    Option<&'static str>,
    Option<&'static str>,
);

fn pixel_room_projection_columns(
    value: Option<&ServerConversationPixelRoomProjection>,
) -> Result<PixelRoomProjectionColumns, ServerConversationError> {
    let Some(value) = value else {
        return Ok((None, None, None, None));
    };
    value
        .validate()
        .map_err(|_| ServerConversationError::invalid())?;
    let x = i16::try_from(value.x_per_mille).map_err(|_| ServerConversationError::invalid())?;
    let y = i16::try_from(value.y_per_mille).map_err(|_| ServerConversationError::invalid())?;
    Ok((
        Some(x),
        Some(y),
        Some(pixel_room_activity_as_str(value.activity)),
        value.furniture_id.map(pixel_room_furniture_as_str),
    ))
}

fn pixel_room_projection_from_row(
    row: &Row,
) -> Result<Option<ServerConversationPixelRoomProjection>, ServerConversationError> {
    let x: Option<i16> = row.get(8);
    let y: Option<i16> = row.get(9);
    let activity: Option<String> = row.get(10);
    let furniture: Option<String> = row.get(11);
    if x.is_none() && y.is_none() && activity.is_none() && furniture.is_none() {
        return Ok(None);
    }
    let projection = ServerConversationPixelRoomProjection {
        x_per_mille: u16::try_from(x.ok_or_else(ServerConversationError::corrupt)?)
            .map_err(|_| ServerConversationError::corrupt())?,
        y_per_mille: u16::try_from(y.ok_or_else(ServerConversationError::corrupt)?)
            .map_err(|_| ServerConversationError::corrupt())?,
        activity: parse_pixel_room_activity(
            activity
                .as_deref()
                .ok_or_else(ServerConversationError::corrupt)?,
        )?,
        furniture_id: furniture
            .as_deref()
            .map(parse_pixel_room_furniture)
            .transpose()?,
    };
    projection
        .validate()
        .map_err(|_| ServerConversationError::corrupt())?;
    Ok(Some(projection))
}

const fn pixel_room_activity_as_str(value: ServerConversationPixelRoomActivity) -> &'static str {
    match value {
        ServerConversationPixelRoomActivity::Moving => "moving",
        ServerConversationPixelRoomActivity::Status => "status",
        ServerConversationPixelRoomActivity::Furniture => "furniture",
    }
}

fn parse_pixel_room_activity(
    value: &str,
) -> Result<ServerConversationPixelRoomActivity, ServerConversationError> {
    match value {
        "moving" => Ok(ServerConversationPixelRoomActivity::Moving),
        "status" => Ok(ServerConversationPixelRoomActivity::Status),
        "furniture" => Ok(ServerConversationPixelRoomActivity::Furniture),
        _ => Err(ServerConversationError::corrupt()),
    }
}

const fn pixel_room_furniture_as_str(
    value: ServerConversationPixelRoomFurnitureId,
) -> &'static str {
    match value {
        ServerConversationPixelRoomFurnitureId::Bookshelf => "bookshelf",
        ServerConversationPixelRoomFurnitureId::Desk => "desk",
        ServerConversationPixelRoomFurnitureId::Sofa => "sofa",
        ServerConversationPixelRoomFurnitureId::TeaTable => "tea_table",
    }
}

fn parse_pixel_room_furniture(
    value: &str,
) -> Result<ServerConversationPixelRoomFurnitureId, ServerConversationError> {
    match value {
        "bookshelf" => Ok(ServerConversationPixelRoomFurnitureId::Bookshelf),
        "desk" => Ok(ServerConversationPixelRoomFurnitureId::Desk),
        "sofa" => Ok(ServerConversationPixelRoomFurnitureId::Sofa),
        "tea_table" => Ok(ServerConversationPixelRoomFurnitureId::TeaTable),
        _ => Err(ServerConversationError::corrupt()),
    }
}

fn parse_presence_state(
    value: &str,
) -> Result<ServerConversationPresenceState, ServerConversationError> {
    match value {
        "available" => Ok(ServerConversationPresenceState::Available),
        "focusing" => Ok(ServerConversationPresenceState::Focusing),
        "busy" => Ok(ServerConversationPresenceState::Busy),
        "away" => Ok(ServerConversationPresenceState::Away),
        _ => Err(ServerConversationError::corrupt()),
    }
}

fn parse_thread_kind(value: &str) -> Result<ServerConversationThreadKind, ServerConversationError> {
    match value {
        "public_room" => Ok(ServerConversationThreadKind::PublicRoom),
        "direct" => Ok(ServerConversationThreadKind::Direct),
        "group" => Ok(ServerConversationThreadKind::Group),
        _ => Err(ServerConversationError::corrupt()),
    }
}

const fn role_kind_as_str(value: ServerRoleKind) -> &'static str {
    match value {
        ServerRoleKind::CoreAdministrator => "core_administrator",
        ServerRoleKind::Administrator => "administrator",
        ServerRoleKind::Member => "member",
        ServerRoleKind::Custom => "custom",
    }
}

fn parse_role_kind(value: &str) -> Result<ServerRoleKind, ServerConversationError> {
    match value {
        "core_administrator" => Ok(ServerRoleKind::CoreAdministrator),
        "administrator" => Ok(ServerRoleKind::Administrator),
        "member" => Ok(ServerRoleKind::Member),
        "custom" => Ok(ServerRoleKind::Custom),
        _ => Err(ServerConversationError::corrupt()),
    }
}

fn random_hex<const N: usize>(crypto: &IdentityCrypto) -> Result<String, ServerConversationError> {
    crypto
        .random_identifier::<N>()
        .map(|bytes| hex(&bytes))
        .map_err(|_| ServerConversationError::new(ServerConversationErrorKind::CryptoFailed))
}

fn hex(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(ALPHABET[(byte >> 4) as usize] as char);
        output.push(ALPHABET[(byte & 0x0f) as usize] as char);
    }
    output
}

fn to_i64(value: u64) -> Result<i64, ServerConversationError> {
    i64::try_from(value).map_err(|_| ServerConversationError::invalid())
}

fn from_i64(value: i64) -> Result<u64, ServerConversationError> {
    u64::try_from(value).map_err(|_| ServerConversationError::corrupt())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerConversationErrorKind {
    InvalidInput,
    IdempotencyConflict,
    IdempotencyCapacityReached,
    LegacySettlementRequired,
    Unavailable,
    DatabaseFailure,
    OutcomeUnknown,
    NotFound,
    AccessDenied,
    TargetOffline,
    SessionClosed,
    SessionRevisionConflict,
    FilesTargetUnsupported,
    StalePolicy,
    StaleSnapshot,
    CorruptRecord,
    CryptoFailed,
}

#[derive(Debug)]
pub struct ServerConversationError {
    kind: ServerConversationErrorKind,
}

impl ServerConversationError {
    /// Native admission adapters use this without accepting a wire-authored
    /// authorization flag or exposing arbitrary database error construction.
    #[must_use]
    pub const fn native_admission_rejected() -> Self {
        Self::new(ServerConversationErrorKind::AccessDenied)
    }

    const fn new(kind: ServerConversationErrorKind) -> Self {
        Self { kind }
    }

    const fn invalid() -> Self {
        Self::new(ServerConversationErrorKind::InvalidInput)
    }

    const fn database() -> Self {
        Self::new(ServerConversationErrorKind::DatabaseFailure)
    }

    const fn corrupt() -> Self {
        Self::new(ServerConversationErrorKind::CorruptRecord)
    }

    #[must_use]
    pub const fn kind(&self) -> ServerConversationErrorKind {
        self.kind
    }
}

impl fmt::Display for ServerConversationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "YiChen server conversation error: {:?}",
            self.kind
        )
    }
}

impl Error for ServerConversationError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_pairs_are_canonical_and_reject_self_chat() {
        assert_eq!(
            normalized_member_pair("b", "a").expect("pair should be canonical"),
            ("a", "b")
        );
        assert_eq!(
            normalized_member_pair("a", "a")
                .expect_err("self chat rejected")
                .kind(),
            ServerConversationErrorKind::InvalidInput
        );
    }

    #[test]
    fn previews_are_bounded_and_single_line() {
        let preview = message_preview(&format!("first\n{}", "x".repeat(400)));
        assert!(!preview.contains('\n'));
        assert!(preview.chars().count() <= SERVER_CONVERSATION_MAX_PREVIEW_CHARS);
    }

    #[test]
    fn public_history_visibility_parser_fails_closed() {
        assert_eq!(
            parse_public_history_visibility(Some("all_active_members")).expect("supported policy"),
            ServerConversationPublicHistoryVisibility::AllActiveMembers
        );
        assert_eq!(
            parse_public_history_visibility(Some("members_since_join"))
                .expect_err("unknown policy must fail closed")
                .kind(),
            ServerConversationErrorKind::CorruptRecord
        );
        assert_eq!(
            parse_public_history_visibility(None)
                .expect_err("missing policy must fail closed")
                .kind(),
            ServerConversationErrorKind::CorruptRecord
        );
    }

    #[test]
    fn all_active_members_policy_starts_at_the_first_public_message() {
        let public_thread = ThreadRecord {
            thread_id: "1".repeat(32),
            kind: ServerConversationThreadKind::PublicRoom,
            direct_member_low_id: None,
            direct_member_high_id: None,
            latest_thread_sequence: 8,
            public_history_visibility: Some(
                ServerConversationPublicHistoryVisibility::AllActiveMembers,
            ),
            group_display_name: None,
        };
        assert_eq!(
            minimum_visible_thread_sequence(&public_thread).expect("complete public history"),
            1
        );

        let mut missing_policy = public_thread;
        missing_policy.public_history_visibility = None;
        assert_eq!(
            minimum_visible_thread_sequence(&missing_policy)
                .expect_err("missing public policy must not expose history")
                .kind(),
            ServerConversationErrorKind::CorruptRecord
        );
    }
}
