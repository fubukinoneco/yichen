use super::*;
use serde::{Serialize, de::DeserializeOwned};
use yichen_contracts::{
    ContractValidationError, SERVER_CONVERSATION_GUEST_AI_BATCH_LIMIT,
    ServerConversationGuestAiAckRequest, ServerConversationGuestAiAckResult,
    ServerConversationGuestAiActor, ServerConversationGuestAiDelivery,
    ServerConversationGuestAiDirectoryPage, ServerConversationGuestAiDirectoryRequest,
    ServerConversationGuestAiPublishRequest, ServerConversationGuestAiPublishResult,
    ServerConversationGuestAiPullRequest, ServerConversationGuestAiPullResult,
    ServerConversationGuestAiRegisterRequest, ServerConversationGuestAiRegisterResult,
    ServerConversationGuestAiStatusRequest, ServerConversationGuestAiStatusResult,
    ServerConversationIngressAuthorKind,
};

#[path = "conversation_guest_media.rs"]
mod media;

struct RelaySession {
    member: ConversationMemberContext,
    person_id: String,
    device_id: String,
    capabilities: Vec<String>,
}

struct RegisteredGuest {
    actor: ServerConversationGuestAiActor,
    watermark: u64,
}

struct RelayMutation<'a> {
    session: &'a ServerConversationSessionRequest,
    source: &'a str,
    actor: Option<&'a str>,
    mutation_id: &'a str,
    now: u64,
    idempotency: &'a IdempotencyContext,
    expires: u64,
    pixel_status: bool,
}

impl PostgresConversationStore {
    pub fn register_guest_ai_idempotent(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ServerConversationGuestAiRegisterRequest,
        now: u64,
        idempotency: &IdempotencyContext,
        replay_expires: u64,
    ) -> Result<
        (
            ServerConversationGuestAiRegisterResult,
            IdempotencyResultOrigin,
        ),
        ServerConversationError,
    > {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        mutate_relay(
            self,
            RelayMutation {
                session,
                source: &request.source_workspace_id,
                actor: None,
                mutation_id: &request.mutation_id,
                now,
                idempotency,
                expires: replay_expires,
                pixel_status: false,
            },
            ServerConversationGuestAiRegisterResult::validate,
            |tx, caller, existing| {
                let (actor_id, watermark) = if let Some(existing) = existing {
                    if !request.enabled || !existing.actor.enabled {
                        tx.execute("DELETE FROM yichen_server.conversation_guest_ai_status WHERE workspace_id=$1 AND actor_id=$2",
                            &[&caller.member.workspace_id, &existing.actor.actor_id]).map_err(|_| ServerConversationError::database())?;
                    }
                    let watermark = if !existing.actor.enabled && request.enabled {
                        tx.execute("DELETE FROM yichen_server.conversation_guest_ai_deliveries WHERE workspace_id=$1 AND actor_id=$2",
                            &[&caller.member.workspace_id, &existing.actor.actor_id]).map_err(|_| ServerConversationError::database())?;
                        lock_workspace_event_sequence(tx, &caller.member.workspace_id)?
                    } else {
                        existing.watermark
                    };
                    (existing.actor.actor_id, watermark)
                } else {
                    let actor_id = random_hex::<16>(&self.crypto)?;
                    tx.execute("INSERT INTO yichen_server.conversation_actors(workspace_id,actor_id) VALUES($1,$2)",
                        &[&caller.member.workspace_id, &actor_id]).map_err(|_| ServerConversationError::database())?;
                    (
                        actor_id,
                        lock_workspace_event_sequence(tx, &caller.member.workspace_id)?,
                    )
                };
                tx.execute("INSERT INTO yichen_server.conversation_guest_ai(workspace_id,owner_member_id,source_workspace_id,actor_id,registered_person_id,registered_device_id,display_name,avatar_data_url,enabled,inbound_workspace_event_sequence,updated_at_unix_ms) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT(workspace_id,owner_member_id) DO UPDATE SET display_name=EXCLUDED.display_name,avatar_data_url=EXCLUDED.avatar_data_url,enabled=EXCLUDED.enabled,inbound_workspace_event_sequence=EXCLUDED.inbound_workspace_event_sequence,updated_at_unix_ms=EXCLUDED.updated_at_unix_ms",
                    &[&caller.member.workspace_id, &caller.member.member_id, &request.source_workspace_id, &actor_id,
                      &caller.person_id, &caller.device_id, &request.display_name, &request.avatar_data_url,
                      &request.enabled, &to_i64(watermark)?, &to_i64(now)?]).map_err(|_| ServerConversationError::database())?;
                Ok(ServerConversationGuestAiRegisterResult {
                    actor: ServerConversationGuestAiActor {
                        actor_id,
                        owner_member_id: caller.member.member_id.clone(),
                        source_workspace_id: request.source_workspace_id.clone(),
                        display_name: request.display_name.clone(),
                        avatar_data_url: request.avatar_data_url.clone(),
                        enabled: request.enabled,
                    },
                    watermark,
                })
            },
        )
    }

    pub fn guest_ai_directory(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ServerConversationGuestAiDirectoryRequest,
        now: u64,
    ) -> Result<ServerConversationGuestAiDirectoryPage, ServerConversationError> {
        self.guest_ai_directory_with_authority(session, request, now, false)
    }

    /// Native-host read path: no bearer scope is fabricated or widened.
    pub fn guest_ai_directory_for_local_host(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ServerConversationGuestAiDirectoryRequest,
        now: u64,
    ) -> Result<ServerConversationGuestAiDirectoryPage, ServerConversationError> {
        self.guest_ai_directory_with_authority(session, request, now, true)
    }

    fn guest_ai_directory_with_authority(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ServerConversationGuestAiDirectoryRequest,
        now: u64,
        native_owner: bool,
    ) -> Result<ServerConversationGuestAiDirectoryPage, ServerConversationError> {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let context = if native_owner {
            native_owner_directory_context(&mut tx, session, now)?
        } else {
            relay_session(&mut tx, session, now, "conversation.read", false)?.member
        };
        let rows = tx.query("SELECT g.actor_id,g.owner_member_id,g.source_workspace_id,g.display_name,g.avatar_data_url,g.enabled FROM yichen_server.conversation_guest_ai g JOIN yichen_server.members m ON m.workspace_id=g.workspace_id AND m.member_id=g.owner_member_id WHERE g.workspace_id=$1 AND g.enabled AND m.status='active' AND ($2::character(32) IS NULL OR g.actor_id>$2) ORDER BY g.actor_id LIMIT $3",
            &[&context.workspace_id, &request.after_actor_id, &(i64::from(request.limit)+1)]).map_err(|_| ServerConversationError::database())?;
        let mut has_more = rows.len() > request.limit as usize;
        let mut page = ServerConversationGuestAiDirectoryPage {
            actors: rows
                .iter()
                .take(request.limit as usize)
                .map(guest_actor_from_row)
                .collect::<Result<_, _>>()?,
            next_after_actor_id: None,
        };
        loop {
            page.next_after_actor_id = has_more
                .then(|| page.actors.last().map(|actor| actor.actor_id.clone()))
                .flatten();
            if response_fits(&page)? {
                break;
            }
            if page.actors.len() <= 1 {
                return Err(ServerConversationError::invalid());
            }
            page.actors.pop();
            has_more = true;
        }
        page.validate()
            .map_err(|_| ServerConversationError::corrupt())?;
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(page)
    }

    pub fn guest_ai_pull(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ServerConversationGuestAiPullRequest,
        now: u64,
    ) -> Result<ServerConversationGuestAiPullResult, ServerConversationError> {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let caller = relay_session(&mut tx, session, now, "conversation.read", true)?;
        lock_relay(&mut tx, &caller)?;
        let guest = registered_guest(&mut tx, &caller, &request.source_workspace_id)?
            .ok_or_else(relay_denied)?;
        if !guest.actor.enabled {
            return Err(relay_denied());
        }
        let rows = tx.query(&format!("SELECT m.message_id,m.thread_id,m.author_member_id,m.author_display_name,m.author_role_id,m.author_role_label,m.author_role_kind,m.reply_to_message_id,m.body_text,m.thread_sequence,m.workspace_event_sequence,m.created_at_unix_ms,t.thread_kind,m.author_member_id=$4 AS local_owner,a.actor_kind='ai' AS bot FROM yichen_server.conversation_messages m JOIN yichen_server.conversation_threads t ON t.workspace_id=m.workspace_id AND t.thread_id=m.thread_id JOIN yichen_server.conversation_actors a ON a.workspace_id=m.workspace_id AND a.actor_id=m.author_member_id WHERE m.workspace_id=$1 AND m.workspace_event_sequence>$2 AND m.author_member_id<>$3 AND {} ORDER BY m.workspace_event_sequence ASC LIMIT $5", relay_visible_thread()),
            &[&caller.member.workspace_id, &to_i64(guest.watermark)?, &guest.actor.actor_id,
              &caller.member.member_id, &i64::from(SERVER_CONVERSATION_GUEST_AI_BATCH_LIMIT)]).map_err(|_| ServerConversationError::database())?;
        let mut result = ServerConversationGuestAiPullResult {
            actor_id: guest.actor.actor_id,
            watermark: guest.watermark,
            deliveries: rows
                .iter()
                .map(|row| {
                    Ok(ServerConversationGuestAiDelivery {
                        message: message_from_row(row)?,
                        group: row.get::<_, String>(12) != "direct",
                        local_owner: row.get(13),
                        author_kind: if row.get::<_, bool>(14) {
                            ServerConversationIngressAuthorKind::Bot
                        } else {
                            ServerConversationIngressAuthorKind::User
                        },
                    })
                })
                .collect::<Result<_, ServerConversationError>>()?,
        };
        while !response_fits(&result)? {
            if result.deliveries.len() <= 1 {
                return Err(ServerConversationError::invalid());
            }
            result.deliveries.pop();
        }
        result
            .validate()
            .map_err(|_| ServerConversationError::corrupt())?;
        // Only the returned bounded batch can later advance the durable ACK cursor.
        tx.execute("DELETE FROM yichen_server.conversation_guest_ai_deliveries WHERE workspace_id=$1 AND actor_id=$2",
            &[&caller.member.workspace_id, &result.actor_id]).map_err(|_| ServerConversationError::database())?;
        for delivery in &result.deliveries {
            tx.execute("INSERT INTO yichen_server.conversation_guest_ai_deliveries(workspace_id,actor_id,message_id,thread_id,workspace_event_sequence) VALUES($1,$2,$3,$4,$5)",
                &[&caller.member.workspace_id, &result.actor_id, &delivery.message.message_id,
                  &delivery.message.thread_id, &to_i64(delivery.message.workspace_event_sequence)?]).map_err(|_| ServerConversationError::database())?;
        }
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(result)
    }

    pub fn acknowledge_guest_ai_idempotent(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ServerConversationGuestAiAckRequest,
        now: u64,
        idempotency: &IdempotencyContext,
        replay_expires: u64,
    ) -> Result<
        (ServerConversationGuestAiAckResult, IdempotencyResultOrigin),
        ServerConversationError,
    > {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        mutate_relay(
            self,
            RelayMutation {
                session,
                source: &request.source_workspace_id,
                actor: Some(&request.actor_id),
                mutation_id: &request.mutation_id,
                now,
                idempotency,
                expires: replay_expires,
                pixel_status: false,
            },
            ServerConversationGuestAiAckResult::validate,
            |tx, caller, guest| {
                let guest = guest.ok_or_else(relay_denied)?;
                if request.sequence > guest.watermark {
                    if tx.query_opt("SELECT 1 FROM yichen_server.conversation_guest_ai_deliveries WHERE workspace_id=$1 AND actor_id=$2 AND workspace_event_sequence=$3",
                        &[&caller.member.workspace_id, &guest.actor.actor_id, &to_i64(request.sequence)?]).map_err(|_| ServerConversationError::database())?.is_none() {
                        return Err(relay_denied());
                    }
                    let delivered = tx.query("SELECT thread_id,workspace_event_sequence FROM yichen_server.conversation_guest_ai_deliveries WHERE workspace_id=$1 AND actor_id=$2 AND workspace_event_sequence<=$3 ORDER BY workspace_event_sequence",
                        &[&caller.member.workspace_id, &guest.actor.actor_id, &to_i64(request.sequence)?]).map_err(|_| ServerConversationError::database())?;
                    for row in &delivered {
                        let thread_id: String = row.get(0);
                        let thread = load_thread_for_member(
                            tx,
                            &caller.member.workspace_id,
                            &thread_id,
                            &guest.actor.actor_id,
                            false,
                        )?;
                        require_human_direct_peer(
                            tx,
                            &caller.member.workspace_id,
                            &thread,
                            &guest.actor.actor_id,
                        )?;
                        tx.execute("INSERT INTO yichen_server.conversation_guest_ai_accepted_threads(workspace_id,actor_id,thread_id,accepted_workspace_event_sequence) VALUES($1,$2,$3,$4) ON CONFLICT(workspace_id,actor_id,thread_id) DO UPDATE SET accepted_workspace_event_sequence=GREATEST(conversation_guest_ai_accepted_threads.accepted_workspace_event_sequence,EXCLUDED.accepted_workspace_event_sequence)",
                            &[&caller.member.workspace_id, &guest.actor.actor_id, &thread_id, &row.get::<_, i64>(1)]).map_err(|_| ServerConversationError::database())?;
                    }
                    tx.execute("UPDATE yichen_server.conversation_guest_ai SET inbound_workspace_event_sequence=$3 WHERE workspace_id=$1 AND actor_id=$2",
                        &[&caller.member.workspace_id, &guest.actor.actor_id, &to_i64(request.sequence)?]).map_err(|_| ServerConversationError::database())?;
                    tx.execute("DELETE FROM yichen_server.conversation_guest_ai_deliveries WHERE workspace_id=$1 AND actor_id=$2 AND workspace_event_sequence<=$3",
                        &[&caller.member.workspace_id, &guest.actor.actor_id, &to_i64(request.sequence)?]).map_err(|_| ServerConversationError::database())?;
                }
                Ok(ServerConversationGuestAiAckResult {
                    actor_id: guest.actor.actor_id,
                    watermark: guest.watermark.max(request.sequence),
                })
            },
        )
    }

    pub fn publish_guest_ai_idempotent(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ServerConversationGuestAiPublishRequest,
        now: u64,
        idempotency: &IdempotencyContext,
        replay_expires: u64,
    ) -> Result<
        (
            ServerConversationGuestAiPublishResult,
            IdempotencyResultOrigin,
        ),
        ServerConversationError,
    > {
        self.publish_guest_ai_content_idempotent(session, request, None, now, idempotency, replay_expires)
    }

    fn publish_guest_ai_content_idempotent(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ServerConversationGuestAiPublishRequest,
        content: Option<&yichen_contracts::ConversationContentV1>,
        now: u64,
        idempotency: &IdempotencyContext,
        replay_expires: u64,
    ) -> Result<(ServerConversationGuestAiPublishResult, IdempotencyResultOrigin), ServerConversationError> {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        let mut live=None;
        let result=mutate_relay(
            self,
            RelayMutation {
                session,
                source: &request.source_workspace_id,
                actor: Some(&request.actor_id),
                mutation_id: &request.mutation_id,
                now,
                idempotency,
                expires: replay_expires,
                pixel_status: false,
            },
            ServerConversationGuestAiPublishResult::validate,
            |tx, caller, guest| {
                let guest = guest.ok_or_else(relay_denied)?;
                let thread = media::accepted_reply_thread(tx, caller, &guest, &request.conversation_id)?;
                if let Some(row) = tx.query_opt("SELECT m.message_id,m.thread_id,m.body_text FROM yichen_server.conversation_guest_ai_reply_receipts r JOIN yichen_server.conversation_messages m USING(workspace_id,message_id) WHERE r.workspace_id=$1 AND r.actor_id=$2 AND r.publication_id=$3",
                    &[&caller.member.workspace_id, &guest.actor.actor_id, &request.publication_id]).map_err(|_| ServerConversationError::database())? {
                    if row.get::<_, String>(1) != request.conversation_id || row.get::<_, String>(2) != request.text {
                        return Err(ServerConversationError::new(ServerConversationErrorKind::IdempotencyConflict));
                    }
                    media::require_same_content(tx, &caller.member.workspace_id, &row.get::<_,String>(0), &request.text, content)?;
                    return Ok(ServerConversationGuestAiPublishResult { message_id: row.get(0) });
                }
                let context = ConversationMemberContext {
                    workspace_id: caller.member.workspace_id.clone(),
                    member_id: guest.actor.actor_id.clone(),
                    display_name: guest.actor.display_name,
                    role_id: "guest_framework".into(),
                    role_label: "Guest Beichen".into(),
                    role_kind: ServerRoleKind::Custom,
                };
                let message = insert_thread_message(
                    &self.crypto,
                    tx,
                    &context,
                    &thread,
                    None,
                    request.text.clone(),
                    now,
                )?;
                if let Some(content) = content {
                    super::content::pin_content(tx, &caller.member.workspace_id, &guest.actor.actor_id,
                        &request.conversation_id, &message.message_id,
                        &yichen_contracts::ConversationMediaPublicationV1::GuestReply {
                            source_workspace_id:request.source_workspace_id.clone(), actor_id:guest.actor.actor_id.clone(),
                            publication_id:request.publication_id.clone()}, content)?;
                }
                tx.execute("INSERT INTO yichen_server.conversation_guest_ai_reply_receipts(workspace_id,actor_id,publication_id,message_id) VALUES($1,$2,$3,$4)",
                    &[&caller.member.workspace_id, &guest.actor.actor_id, &request.publication_id, &message.message_id]).map_err(|_| ServerConversationError::database())?;
                if content.is_some() {
                    publication::record_guest_batch(tx, &self.crypto, &caller.member.workspace_id,
                        &request.conversation_id, &guest.actor.actor_id, &request.publication_id)?;
                }
                live=crate::live_conversation::server_message_body(&caller.member.workspace_id,&message,"assistant");
                Ok(ServerConversationGuestAiPublishResult {
                    message_id: message.message_id,
                })
            },
        )?;
        if let Some(body)=live {crate::live_conversation::publish_committed_body(session.workspace_id.as_str(),body);}
        Ok(result)
    }

    pub fn update_guest_ai_status_idempotent(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ServerConversationGuestAiStatusRequest,
        now: u64,
        idempotency: &IdempotencyContext,
        replay_expires: u64,
    ) -> Result<
        (
            ServerConversationGuestAiStatusResult,
            IdempotencyResultOrigin,
        ),
        ServerConversationError,
    > {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        mutate_relay(
            self,
            RelayMutation {
                session,
                source: &request.source_workspace_id,
                actor: Some(&request.actor_id),
                mutation_id: &request.mutation_id,
                now,
                idempotency,
                expires: replay_expires,
                pixel_status: true,
            },
            ServerConversationGuestAiStatusResult::validate,
            |tx, caller, guest| {
                let guest = guest.ok_or_else(relay_denied)?;
                tx.execute("INSERT INTO yichen_server.conversation_guest_ai_status(workspace_id,actor_id,phase,updated_at_unix_ms) VALUES($1,$2,$3,$4) ON CONFLICT(workspace_id,actor_id) DO UPDATE SET phase=EXCLUDED.phase,updated_at_unix_ms=EXCLUDED.updated_at_unix_ms",
                    &[&caller.member.workspace_id, &guest.actor.actor_id, &request.phase.as_str(), &to_i64(now)?]).map_err(|_| ServerConversationError::database())?;
                Ok(ServerConversationGuestAiStatusResult {
                    actor_id: guest.actor.actor_id,
                    phase: request.phase,
                })
            },
        )
    }
}

fn native_owner_directory_context(
    tx: &mut Transaction<'_>,
    session: &ServerConversationSessionRequest,
    now: u64,
) -> Result<ConversationMemberContext, ServerConversationError> {
    session
        .validate()
        .map_err(|_| ServerConversationError::invalid())?;
    if now == 0 {
        return Err(ServerConversationError::invalid());
    }
    let context = load_member_context(tx, session, now, true)?;
    if tx.query_opt(
        "SELECT 1 FROM yichen_server.short_sessions s
         JOIN yichen_server.owners o ON o.workspace_id=s.workspace_id AND o.person_id=s.person_id AND o.device_id=s.device_id
         JOIN yichen_server.member_devices d ON d.workspace_id=s.workspace_id AND d.member_id=s.member_id AND d.device_id=s.device_id AND d.actor_person_id=s.person_id AND d.status='allowed'
         JOIN yichen_server.workspaces w ON w.workspace_id=s.workspace_id AND w.state='active'
         WHERE s.workspace_id=$1 AND s.session_id=$2 AND s.member_id=$3 FOR SHARE OF o,d,w",
        &[&session.workspace_id, &session.session_id, &session.member_id],
    ).map_err(|_| ServerConversationError::database())?.is_none() {
        return Err(relay_denied());
    }
    Ok(context)
}

fn relay_session(
    tx: &mut Transaction<'_>,
    session: &ServerConversationSessionRequest,
    now: u64,
    capability: &str,
    guest_operation: bool,
) -> Result<RelaySession, ServerConversationError> {
    session
        .validate()
        .map_err(|_| ServerConversationError::invalid())?;
    if now == 0 {
        return Err(ServerConversationError::invalid());
    }
    let member = load_member_context(tx, session, now, true)?;
    let row = tx.query_opt("SELECT s.person_id,s.device_id,c.capabilities_json FROM yichen_server.short_sessions s JOIN yichen_server.member_devices d ON d.workspace_id=s.workspace_id AND d.member_id=s.member_id AND d.device_id=s.device_id AND d.actor_person_id=s.person_id AND d.status='allowed' JOIN yichen_server.session_capabilities c ON c.session_id=s.session_id JOIN yichen_server.workspaces w ON w.workspace_id=s.workspace_id AND w.state='active' WHERE s.workspace_id=$1 AND s.session_id=$2 AND s.member_id=$3 FOR SHARE OF d,c,w",
        &[&session.workspace_id, &session.session_id, &session.member_id]).map_err(|_| ServerConversationError::database())?.ok_or_else(relay_denied)?;
    let capabilities: Vec<String> =
        serde_json::from_str(row.get(2)).map_err(|_| ServerConversationError::corrupt())?;
    if !capabilities.iter().any(|candidate| candidate == capability) {
        return Err(relay_denied());
    }
    if guest_operation && tx.query_opt(
        "SELECT 1 FROM yichen_server.owners WHERE workspace_id=$1 AND person_id=$2 AND device_id=$3 FOR SHARE",
        &[&session.workspace_id, &row.get::<_, String>(0), &row.get::<_, String>(1)],
    ).map_err(|_| ServerConversationError::database())?.is_some() {
        return Err(relay_denied());
    }
    Ok(RelaySession {
        member,
        person_id: row.get(0),
        device_id: row.get(1),
        capabilities,
    })
}

fn lock_relay(
    tx: &mut Transaction<'_>,
    caller: &RelaySession,
) -> Result<(), ServerConversationError> {
    let key = format!(
        "guest_ai:{}:{}",
        caller.member.workspace_id, caller.member.member_id
    );
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
        &[&key],
    )
    .map_err(|_| ServerConversationError::database())?;
    Ok(())
}

fn registered_guest(
    tx: &mut Transaction<'_>,
    caller: &RelaySession,
    source: &str,
) -> Result<Option<RegisteredGuest>, ServerConversationError> {
    let row = tx.query_opt("SELECT actor_id,owner_member_id,source_workspace_id,display_name,avatar_data_url,enabled,inbound_workspace_event_sequence,registered_person_id,registered_device_id FROM yichen_server.conversation_guest_ai WHERE workspace_id=$1 AND owner_member_id=$2 FOR UPDATE",
        &[&caller.member.workspace_id, &caller.member.member_id]).map_err(|_| ServerConversationError::database())?;
    row.map(|row| {
        if row.get::<_, String>(2) != source
            || row.get::<_, String>(7) != caller.person_id
            || row.get::<_, String>(8) != caller.device_id
        {
            return Err(relay_denied());
        }
        Ok(RegisteredGuest {
            actor: guest_actor_from_row(&row)?,
            watermark: from_i64(row.get(6))?,
        })
    })
    .transpose()
}

fn guest_actor_from_row(
    row: &Row,
) -> Result<ServerConversationGuestAiActor, ServerConversationError> {
    let actor = ServerConversationGuestAiActor {
        actor_id: row.get(0),
        owner_member_id: row.get(1),
        source_workspace_id: row.get(2),
        display_name: row.get(3),
        avatar_data_url: row.get(4),
        enabled: row.get(5),
    };
    actor
        .validate()
        .map_err(|_| ServerConversationError::corrupt())?;
    Ok(actor)
}

fn relay_visible_thread() -> &'static str {
    "(t.thread_kind='public_room' OR (t.thread_kind='direct' AND (t.direct_member_low_id=$3 OR t.direct_member_high_id=$3) AND EXISTS(SELECT 1 FROM yichen_server.conversation_actors peer WHERE peer.workspace_id=t.workspace_id AND peer.actor_id=CASE WHEN t.direct_member_low_id=$3 THEN t.direct_member_high_id ELSE t.direct_member_low_id END AND peer.actor_kind='human')) OR (t.thread_kind='group' AND EXISTS(SELECT 1 FROM yichen_server.conversation_groups g JOIN yichen_server.conversation_group_members gm ON gm.workspace_id=g.workspace_id AND gm.thread_id=g.thread_id WHERE g.workspace_id=t.workspace_id AND g.thread_id=t.thread_id AND g.dissolved_at_unix_ms IS NULL AND gm.actor_id=$3)))"
}

fn require_human_direct_peer(
    tx: &mut Transaction<'_>,
    workspace: &str,
    thread: &ThreadRecord,
    actor: &str,
) -> Result<(), ServerConversationError> {
    if thread.kind != ServerConversationThreadKind::Direct {
        return Ok(());
    }
    let peer = if thread.direct_member_low_id.as_deref() == Some(actor) {
        &thread.direct_member_high_id
    } else {
        &thread.direct_member_low_id
    };
    if tx.query_opt("SELECT 1 FROM yichen_server.conversation_actors WHERE workspace_id=$1 AND actor_id=$2 AND actor_kind='human'",
        &[&workspace, &peer]).map_err(|_| ServerConversationError::database())?.is_none() { return Err(relay_denied()); }
    Ok(())
}

fn response_fits(result: &impl Serialize) -> Result<bool, ServerConversationError> {
    Ok(serde_json::to_vec(result)
        .map_err(|_| ServerConversationError::corrupt())?
        .len()
        <= WORKSPACE_REMOTE_CAPABILITY_MAX_RESULT_BYTES
            .min(64 * 1024)
            .saturating_sub(1024))
}

fn relay_denied() -> ServerConversationError {
    ServerConversationError::new(ServerConversationErrorKind::AccessDenied)
}

fn mutate_relay<R: Serialize + DeserializeOwned>(
    store: &PostgresConversationStore,
    request: RelayMutation<'_>,
    validate: impl Fn(&R) -> Result<(), ContractValidationError>,
    write: impl FnOnce(
        &mut Transaction<'_>,
        &RelaySession,
        Option<RegisteredGuest>,
    ) -> Result<R, ServerConversationError>,
) -> Result<(R, IdempotencyResultOrigin), ServerConversationError> {
    validate_idempotency(
        request.idempotency,
        request.mutation_id,
        request.now,
        request.expires,
    )?;
    let mut client = store.lock_client()?;
    let mut tx = client
        .transaction()
        .map_err(|_| ServerConversationError::database())?;
    lock_mutation(
        &mut tx,
        &request.session.workspace_id,
        &request.session.member_id,
        request.idempotency,
    )?;
    let caller = relay_session(
        &mut tx,
        request.session,
        request.now,
        if request.pixel_status {
            "pixel_room.presence"
        } else {
            "conversation.write"
        },
        true,
    )?;
    lock_relay(&mut tx, &caller)?;
    let guest = registered_guest(&mut tx, &caller, request.source)?;
    if request.actor.is_some_and(|actor| {
        guest
            .as_ref()
            .is_none_or(|guest| guest.actor.actor_id != actor)
    }) {
        return Err(relay_denied());
    }
    if request.pixel_status {
        let guest = guest.as_ref().ok_or_else(relay_denied)?;
        if !caller.capabilities.iter().any(|capability| capability == "conversation.write")
            || !guest.actor.enabled || tx.query_opt("SELECT 1 FROM yichen_server.workspace_content_exports e WHERE e.workspace_id=$1 AND e.content_id='server.pixel_room' AND e.enabled AND EXISTS(SELECT 1 FROM yichen_server.pixel_room_world_presence p WHERE p.workspace_id=e.workspace_id AND p.member_id=$2 AND p.actor_kind='beichen') AND NOT EXISTS(SELECT 1 FROM yichen_server.owners o JOIN yichen_server.members m ON m.workspace_id=o.workspace_id AND m.person_id=o.person_id WHERE o.workspace_id=e.workspace_id AND m.member_id=$2) FOR SHARE OF e",
            &[&caller.member.workspace_id, &caller.member.member_id]).map_err(|_| ServerConversationError::database())?.is_none() {
            return Err(relay_denied());
        }
    }
    prune_replays(
        &mut tx,
        &caller.member.workspace_id,
        &caller.member.member_id,
        request.idempotency,
        request.now,
    )?;
    if let Some(encoded) = load_replay(
        &mut tx,
        &caller.member.workspace_id,
        &caller.member.member_id,
        request.idempotency,
    )? {
        let result =
            serde_json::from_str(&encoded).map_err(|_| ServerConversationError::corrupt())?;
        validate(&result).map_err(|_| ServerConversationError::corrupt())?;
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        return Ok((result, IdempotencyResultOrigin::Reused));
    }
    ensure_replay_capacity(
        &mut tx,
        &caller.member.workspace_id,
        &caller.member.member_id,
        request.now,
    )?;
    let result = write(&mut tx, &caller, guest)?;
    validate(&result).map_err(|_| ServerConversationError::corrupt())?;
    insert_replay(
        &mut tx,
        &caller.member.workspace_id,
        &caller.member.member_id,
        request.idempotency,
        &serde_json::to_string(&result).map_err(|_| ServerConversationError::corrupt())?,
        request.now,
        request.expires,
    )?;
    tx.commit()
        .map_err(|_| ServerConversationError::database())?;
    Ok((result, IdempotencyResultOrigin::Executed))
}
