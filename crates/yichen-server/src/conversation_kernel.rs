use super::*;

pub(super) struct ConversationRoleSnapshot {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) kind: ServerRoleKind,
}

pub(super) struct ConversationAuthorSnapshot {
    pub(super) scope_id: String,
    pub(super) actor_id: String,
    pub(super) kind: String,
    pub(super) display_name: String,
    pub(super) role: Option<ConversationRoleSnapshot>,
    pub(super) native_principal_id: Option<String>,
    pub(super) source_device_id: Option<String>,
    pub(super) source_workspace_id: Option<String>,
    pub(super) avatar_data_url: Option<String>,
}

pub(super) struct ConversationStoredMessage {
    pub(super) message_id: String,
    pub(super) thread_id: String,
    pub(super) author: ConversationAuthorSnapshot,
    pub(super) reply_to_message_id: Option<String>,
    pub(super) body: String,
    pub(super) thread_sequence: u64,
    pub(super) workspace_event_sequence: u64,
    pub(super) created_at_ms: u64,
}

impl ConversationStoredMessage {
    pub(super) fn live_body(
        &self,
        workspace_id: &str,
        channel: yichen_contracts::BeichenActivityChannel,
    ) -> Option<yichen_contracts::ConversationLiveBody> {
        let author_id = if channel == yichen_contracts::BeichenActivityChannel::PersonalFramework {
            self.author.native_principal_id.clone()?
        } else {
            self.author.actor_id.clone()
        };
        let role = match self.author.kind.as_str() { "human" => "user", "ai" => "assistant", _ => return None };
        let body = yichen_contracts::ConversationLiveBody {
            sequence:self.workspace_event_sequence, channel, workspace_id:workspace_id.into(),
            conversation_id:self.thread_id.clone(), message_id:self.message_id.clone(), author_id,
            role:role.into(), text:self.body.clone(),
        };
        body.validate().ok()?;
        Some(body)
    }

    pub(super) fn into_server(self) -> Result<ServerConversationMessage, ServerConversationError> {
        let role = self
            .author
            .role
            .ok_or_else(ServerConversationError::corrupt)?;
        let message = ServerConversationMessage {
            message_id: self.message_id,
            thread_id: self.thread_id,
            author_member_id: self.author.actor_id,
            author_display_name: self.author.display_name,
            author_role_id: role.id,
            author_role_label: role.label,
            author_role_kind: role.kind,
            reply_to_message_id: self.reply_to_message_id,
            body_text: self.body,
            thread_sequence: self.thread_sequence,
            workspace_event_sequence: self.workspace_event_sequence,
            created_at_unix_ms: self.created_at_ms,
        };
        message
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        Ok(message)
    }
}

pub(super) fn insert_conversation_message(
    crypto: &IdentityCrypto,
    tx: &mut Transaction<'_>,
    author: ConversationAuthorSnapshot,
    thread: &ThreadRecord,
    reply_to_message_id: Option<String>,
    body: String,
    now: u64,
) -> Result<ConversationStoredMessage, ServerConversationError> {
    insert_conversation_message_with_origin(crypto,tx,author,thread,reply_to_message_id,body,now,None)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn insert_conversation_message_with_origin(
    crypto:&IdentityCrypto,tx:&mut Transaction<'_>,author:ConversationAuthorSnapshot,thread:&ThreadRecord,
    reply_to_message_id:Option<String>,body:String,now:u64,native_origin:Option<&str>,
) -> Result<ConversationStoredMessage,ServerConversationError> {
    if body.trim().is_empty() || body.chars().count() > 4000 || body.len() > 16000 {
        return Err(ServerConversationError::invalid());
    }
    let workspace_event_sequence = next_workspace_event_sequence(tx, &author.scope_id)?;
    let message = ConversationStoredMessage {
        message_id: random_hex::<16>(crypto)?,
        thread_id: thread.thread_id.clone(),
        author,
        reply_to_message_id,
        body,
        thread_sequence: thread
            .latest_thread_sequence
            .checked_add(1)
            .ok_or_else(ServerConversationError::corrupt)?,
        workspace_event_sequence,
        created_at_ms: now,
    };
    let role_id = message.author.role.as_ref().map(|role| role.id.as_str());
    let role_label = message.author.role.as_ref().map(|role| role.label.as_str());
    let role_kind = message
        .author
        .role
        .as_ref()
        .map(|role| role_kind_as_str(role.kind));
    tx.execute(
        "INSERT INTO yichen_server.conversation_messages (
            message_id, workspace_id, thread_id, author_member_id,
            author_display_name, author_role_id, author_role_label, author_role_kind,
            reply_to_message_id, body_text, thread_sequence, workspace_event_sequence,
            created_at_unix_ms, author_kind, author_native_principal_id,
            author_source_device_id, author_source_workspace_id, author_avatar_data_url,pdi_author_origin_json
         ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)",
        &[
            &message.message_id,
            &message.author.scope_id,
            &message.thread_id,
            &message.author.actor_id,
            &message.author.display_name,
            &role_id,
            &role_label,
            &role_kind,
            &message.reply_to_message_id,
            &message.body,
            &to_i64(message.thread_sequence)?,
            &to_i64(message.workspace_event_sequence)?,
            &to_i64(now)?,
            &message.author.kind,
            &message.author.native_principal_id,
            &message.author.source_device_id,
            &message.author.source_workspace_id,
            &message.author.avatar_data_url,
            &native_origin,
        ],
    )
    .map_err(|_| ServerConversationError::database())?;
    if tx
        .execute(
            "UPDATE yichen_server.conversation_threads
         SET latest_thread_sequence=$3, latest_workspace_event_sequence=$4, updated_at_unix_ms=$5
         WHERE workspace_id=$1 AND thread_id=$2",
            &[
                &message.author.scope_id,
                &message.thread_id,
                &to_i64(message.thread_sequence)?,
                &to_i64(message.workspace_event_sequence)?,
                &to_i64(now)?,
            ],
        )
        .map_err(|_| ServerConversationError::database())?
        != 1
    {
        return Err(ServerConversationError::corrupt());
    }
    Ok(message)
}

pub(super) fn ensure_direct_thread(
    crypto: &IdentityCrypto,
    tx: &mut Transaction<'_>,
    scope_id: &str,
    left_actor: &str,
    right_actor: &str,
    now: u64,
) -> Result<String, ServerConversationError> {
    let (low, high) = normalized_member_pair(left_actor, right_actor)?;
    let candidate = random_hex::<16>(crypto)?;
    tx.execute(
        "INSERT INTO yichen_server.conversation_threads (
            thread_id, workspace_id, thread_kind, direct_member_low_id,
            direct_member_high_id, created_at_unix_ms, updated_at_unix_ms
         ) VALUES ($1,$2,'direct',$3,$4,$5,$5) ON CONFLICT DO NOTHING",
        &[&candidate, &scope_id, &low, &high, &to_i64(now)?],
    )
    .map_err(|_| ServerConversationError::database())?;
    tx.query_opt(
        "SELECT thread_id FROM yichen_server.conversation_threads
         WHERE workspace_id=$1 AND thread_kind='direct'
           AND direct_member_low_id=$2 AND direct_member_high_id=$3 AND is_default_direct_pair",
        &[&scope_id, &low, &high],
    )
    .map_err(|_| ServerConversationError::database())?
    .map(|row| row.get(0))
    .ok_or_else(ServerConversationError::corrupt)
}

pub(super) fn insert_conversation_group(
    crypto: &IdentityCrypto,
    tx: &mut Transaction<'_>,
    scope_id: &str,
    creator_actor_id: &str,
    display_name: &str,
    actor_ids: &[String],
    now: u64,
) -> Result<String, ServerConversationError> {
    let thread_id = random_hex::<16>(crypto)?;
    let timestamp = to_i64(now)?;
    tx.execute(
        "INSERT INTO yichen_server.conversation_threads
         (thread_id,workspace_id,thread_kind,created_at_unix_ms,updated_at_unix_ms)
         VALUES ($1,$2,'group',$3,$3)",
        &[&thread_id, &scope_id, &timestamp],
    ).map_err(|_| ServerConversationError::database())?;
    tx.execute(
        "INSERT INTO yichen_server.conversation_groups
         (workspace_id,thread_id,display_name,creator_member_id,created_at_unix_ms)
         VALUES ($1,$2,$3,$4,$5)",
        &[&scope_id, &thread_id, &display_name, &creator_actor_id, &timestamp],
    ).map_err(|_| ServerConversationError::database())?;
    for actor_id in actor_ids {
        tx.execute(
            "INSERT INTO yichen_server.conversation_group_members (workspace_id,thread_id,actor_id)
             VALUES ($1,$2,$3)",
            &[&scope_id, &thread_id, actor_id],
        ).map_err(|_| ServerConversationError::database())?;
    }
    next_workspace_event_sequence(tx, scope_id)?;
    Ok(thread_id)
}
