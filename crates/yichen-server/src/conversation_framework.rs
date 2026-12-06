use super::*;

#[derive(Clone, Debug)]
pub struct FrameworkConversationActor {
    pub actor_id: String,
    pub enabled: bool,
}

#[derive(Clone, Debug)]
pub struct FrameworkConversationIngress {
    pub message: ServerConversationMessage,
    pub group: bool,
    /// A managed account's audit person is not the native owner's membership.
    pub local_owner: bool,
    pub author_kind: yichen_contracts::ServerConversationIngressAuthorKind,
}

pub(crate) fn begin_framework_capture(
    tx: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<(), ServerConversationError> {
    tx.execute(
        "INSERT INTO yichen_server.framework_connector (workspace_id) VALUES ($1)
        ON CONFLICT (workspace_id) DO NOTHING",
        &[&workspace_id],
    )
    .map_err(|_| ServerConversationError::database())?;
    tx.query_one(
        "SELECT workspace_id FROM yichen_server.framework_connector
        WHERE workspace_id = $1 FOR UPDATE",
        &[&workspace_id],
    )
    .map_err(|_| ServerConversationError::database())?;
    let watermark = lock_workspace_event_sequence(tx, workspace_id)?;
    tx.execute(
        "UPDATE yichen_server.framework_connector SET inbound_workspace_event_sequence = $2
        WHERE workspace_id = $1",
        &[&workspace_id, &to_i64(watermark)?],
    )
    .map_err(|_| ServerConversationError::database())?;
    Ok(())
}

impl PostgresConversationStore {
    pub fn framework_public_profile(
        &self,
        workspace_id: &str,
        known_revision: Option<u64>,
    ) -> Result<serde_json::Value, ServerConversationError> {
        let row = self.lock_client()?.query_opt(
            "SELECT e.enabled, f.actor_id, f.display_name, f.avatar_data_url, f.profile_revision
             FROM yichen_server.workspace_content_exports e
             LEFT JOIN yichen_server.framework_connector f ON f.workspace_id = e.workspace_id
             WHERE e.workspace_id = $1 AND e.content_id = 'server.beichen_chat'", &[&workspace_id],
        ).map_err(|_| ServerConversationError::database())?.ok_or_else(ServerConversationError::corrupt)?;
        if !row.get::<_, bool>(0) {
            return Ok(serde_json::json!({"enabled": false}));
        }
        let member_id: Option<String> = row.get(1);
        if member_id.is_none() {
            return Err(ServerConversationError::new(
                ServerConversationErrorKind::Unavailable,
            ));
        }
        let revision: Option<i64> = row.get(4);
        let revision = from_i64(revision.ok_or_else(|| {
            ServerConversationError::new(ServerConversationErrorKind::Unavailable)
        })?)?;
        if known_revision == Some(revision) {
            return Ok(
                serde_json::json!({"enabled": true, "not_modified": true, "member_id": member_id}),
            );
        }
        Ok(serde_json::json!({"enabled": true, "member_id": member_id,
            "display_name": row.get::<_, Option<String>>(2),
            "avatar_data_url": row.get::<_, Option<String>>(3), "revision": revision}))
    }

    pub fn framework_is_configured(
        &self,
        workspace_id: &str,
    ) -> Result<bool, ServerConversationError> {
        Ok(self.lock_client()?.query_opt(
            "SELECT e.enabled OR EXISTS (
                SELECT 1 FROM yichen_server.framework_connector f WHERE f.workspace_id = e.workspace_id)
             FROM yichen_server.workspace_content_exports e
             WHERE e.workspace_id = $1 AND e.content_id = 'server.beichen_chat'", &[&workspace_id],
        ).map_err(|_| ServerConversationError::database())?.is_some_and(|row| row.get(0)))
    }

    /// Host-only conversation identity, deliberately absent from server membership.
    pub fn synchronize_framework_actor(
        &self,
        workspace_id: &str,
        display_name: &str,
        avatar_data_url: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<FrameworkConversationActor, ServerConversationError> {
        if display_name.trim().is_empty()
            || display_name.chars().count() > 128
            || avatar_data_url
                .is_some_and(|value| value.len() > 32_768 || !value.starts_with("data:image/"))
        {
            return Err(ServerConversationError::invalid());
        }
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let row = tx
            .query_opt(
                "SELECT e.enabled
             FROM yichen_server.workspaces w
             JOIN yichen_server.workspace_content_exports e ON e.workspace_id = w.workspace_id
               AND e.content_id = 'server.beichen_chat'
             WHERE w.workspace_id = $1 FOR UPDATE OF w",
                &[&workspace_id],
            )
            .map_err(|_| ServerConversationError::database())?
            .ok_or_else(ServerConversationError::invalid)?;
        let enabled: bool = row.get(0);
        let existing = tx
            .query_opt(
                "SELECT actor_id FROM yichen_server.framework_connector WHERE workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(|_| ServerConversationError::database())?;
        let actor_id: String = match existing.and_then(|row| row.get::<_, Option<String>>(0)) {
            Some(actor_id) => actor_id,
            None => {
                let actor_id = random_hex::<16>(&self.crypto)?;
                tx.execute(
                    "INSERT INTO yichen_server.conversation_actors (workspace_id, actor_id)
                     VALUES ($1, $2)",
                    &[&workspace_id, &actor_id],
                )
                .map_err(|_| ServerConversationError::database())?;
                tx.execute(
                    "INSERT INTO yichen_server.framework_connector (workspace_id, actor_id)
                     VALUES ($1, $2) ON CONFLICT (workspace_id) DO UPDATE SET actor_id = EXCLUDED.actor_id", &[&workspace_id, &actor_id],
                ).map_err(|_| ServerConversationError::database())?;
                actor_id
            }
        };
        tx.execute(
            "UPDATE yichen_server.framework_connector
             SET display_name = $2, avatar_data_url = $3, profile_revision = $4
             WHERE workspace_id = $1 AND (display_name IS DISTINCT FROM $2 OR avatar_data_url IS DISTINCT FROM $3)",
            &[&workspace_id, &display_name, &avatar_data_url, &to_i64(now_unix_ms)?],
        ).map_err(|_| ServerConversationError::database())?;
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(FrameworkConversationActor { actor_id, enabled })
    }

    /// Reads only public messages and conversations addressed to this actor.
    pub fn framework_ingress_batch(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<FrameworkConversationIngress>, ServerConversationError> {
        let mut client = self.lock_client()?;
        let rows = client
            .query(
                "SELECT m.message_id, m.thread_id, m.author_member_id, m.author_display_name,
                    m.author_role_id, m.author_role_label, m.author_role_kind,
                    m.reply_to_message_id, m.body_text, m.thread_sequence,
                    m.workspace_event_sequence, m.created_at_unix_ms, t.thread_kind,
                    EXISTS (
                        SELECT 1 FROM yichen_server.members author
                        JOIN yichen_server.owners owner ON owner.workspace_id = author.workspace_id
                          AND owner.person_id = author.person_id
                        WHERE author.workspace_id = m.workspace_id AND author.member_id = m.author_member_id
                          AND NOT author.account_managed
                    ) AS local_owner, author_actor.actor_kind = 'ai' AS bot
             FROM yichen_server.framework_connector f
             JOIN yichen_server.workspace_content_exports e ON e.workspace_id = f.workspace_id
               AND e.content_id = 'server.beichen_chat' AND e.enabled
             JOIN yichen_server.conversation_messages m ON m.workspace_id = f.workspace_id
               AND m.workspace_event_sequence > f.inbound_workspace_event_sequence
               AND m.author_member_id <> f.actor_id
             JOIN yichen_server.conversation_threads t ON t.thread_id = m.thread_id
             JOIN yichen_server.conversation_actors author_actor
               ON author_actor.workspace_id = m.workspace_id AND author_actor.actor_id = m.author_member_id
             WHERE f.workspace_id = $1 AND (t.thread_kind = 'public_room'
                OR t.direct_member_low_id = f.actor_id OR t.direct_member_high_id = f.actor_id
                OR (t.thread_kind = 'group' AND EXISTS (
                    SELECT 1 FROM yichen_server.conversation_groups g
                    JOIN yichen_server.conversation_group_members gm
                      ON gm.workspace_id = g.workspace_id AND gm.thread_id = g.thread_id
                    WHERE g.workspace_id = t.workspace_id AND g.thread_id = t.thread_id
                      AND g.dissolved_at_unix_ms IS NULL AND gm.actor_id = f.actor_id)))
             ORDER BY m.workspace_event_sequence ASC LIMIT 32",
                &[&workspace_id],
            )
            .map_err(|_| ServerConversationError::database())?;
        rows.iter()
            .map(|row| {
                Ok(FrameworkConversationIngress {
                    message: message_from_row(row)?,
                    group: row.get::<_, String>(12) != "direct",
                    local_owner: row.get(13),
                    author_kind: if row.get::<_, bool>(14) {
                        yichen_contracts::ServerConversationIngressAuthorKind::Bot
                    } else { yichen_contracts::ServerConversationIngressAuthorKind::User },
                })
            })
            .collect()
    }

    pub fn acknowledge_framework_ingress(
        &self,
        workspace_id: &str,
        accepted_workspace_event_sequence: u64,
    ) -> Result<(), ServerConversationError> {
        self.lock_client()?
            .execute(
                "UPDATE yichen_server.framework_connector
             SET inbound_workspace_event_sequence = GREATEST(inbound_workspace_event_sequence, $2)
             WHERE workspace_id = $1",
                &[&workspace_id, &to_i64(accepted_workspace_event_sequence)?],
            )
            .map_err(|_| ServerConversationError::database())?;
        Ok(())
    }

    /// An accepted outbox response may finish after the export is disabled.
    /// This operation is deliberately absent from the remote capability registry.
    pub fn publish_framework_reply(
        &self,
        workspace_id: &str,
        thread_id: &str,
        response_id: &str,
        text: &str,
        now_unix_ms: u64,
    ) -> Result<String, ServerConversationError> {
        self.publish_framework_reply_with_live_body(workspace_id,thread_id,response_id,text,now_unix_ms,false)
    }

    /// The native delivery owner supplies a display-only classification from HubResponse.
    pub fn publish_framework_reply_with_live_body(
        &self,workspace_id:&str,thread_id:&str,response_id:&str,text:&str,now_unix_ms:u64,live_body:bool,
    ) -> Result<String,ServerConversationError> {
        if response_id.is_empty() || response_id.len() > 256 {
            return Err(ServerConversationError::invalid());
        }
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let row = tx
            .query_opt(
                "SELECT f.actor_id, f.display_name
             FROM yichen_server.framework_connector f
             WHERE f.workspace_id = $1 AND f.actor_id IS NOT NULL FOR UPDATE OF f",
                &[&workspace_id],
            )
            .map_err(|_| ServerConversationError::database())?
            .ok_or_else(ServerConversationError::invalid)?;
        let context = ConversationMemberContext {
            workspace_id: workspace_id.to_owned(),
            member_id: row.get(0),
            display_name: row.get(1),
            // Compatibility metadata in conversation records, never server roles.
            role_id: "framework".into(),
            role_label: "Beichen".into(),
            role_kind: ServerRoleKind::Custom,
        };
        let thread =
            load_thread_for_member(&mut tx, workspace_id, thread_id, &context.member_id, true)?;
        if let Some(receipt) = tx
            .query_opt(
                "SELECT r.message_id, m.thread_id FROM yichen_server.framework_reply_receipts r
             JOIN yichen_server.conversation_messages m ON m.message_id = r.message_id
             WHERE r.workspace_id = $1 AND r.response_id = $2",
                &[&workspace_id, &response_id],
            )
            .map_err(|_| ServerConversationError::database())?
        {
            if receipt.get::<_, String>(1) != thread_id {
                return Err(ServerConversationError::invalid());
            }
            return Ok(receipt.get(0));
        }
        let message = insert_thread_message(
            &self.crypto,
            &mut tx,
            &context,
            &thread,
            None,
            text.to_owned(),
            now_unix_ms,
        )?;
        tx.execute(
            "INSERT INTO yichen_server.framework_reply_receipts (workspace_id, response_id, message_id)
             VALUES ($1, $2, $3)", &[&workspace_id, &response_id, &message.message_id],
        ).map_err(|_| ServerConversationError::database())?;
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        if live_body && let Some(body)=crate::live_conversation::server_message_body(workspace_id,&message,"assistant") {
            crate::live_conversation::publish_committed_body(workspace_id,body);
        }
        Ok(message.message_id)
    }
}
