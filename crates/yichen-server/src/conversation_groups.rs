use super::*;

/// Not a wire field: only authenticated local-host dispatch may select LocalHost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerConversationGroupAuthority {
    Creator,
    LocalHost,
}

impl PostgresConversationStore {
    pub fn create_group_idempotent(
        &self,
        request: &ServerConversationGroupCreateRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<(ServerConversationGroupSummary, IdempotencyResultOrigin), ServerConversationError>
    {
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
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        lock_mutation(
            &mut tx,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context =
            load_member_context(&mut tx, &request.session, request.created_at_unix_ms, true)?;
        prune_replays(
            &mut tx,
            &context.workspace_id,
            &context.member_id,
            idempotency,
            request.created_at_unix_ms,
        )?;
        if let Some(json) = load_replay(
            &mut tx,
            &context.workspace_id,
            &context.member_id,
            idempotency,
        )? {
            let result: ServerConversationGroupSummary =
                serde_json::from_str(&json).map_err(|_| ServerConversationError::corrupt())?;
            result
                .validate()
                .map_err(|_| ServerConversationError::corrupt())?;
            tx.commit()
                .map_err(|_| ServerConversationError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        ensure_replay_capacity(
            &mut tx,
            &context.workspace_id,
            &context.member_id,
            request.created_at_unix_ms,
        )?;
        let mut actor_ids = request.member_ids.clone();
        actor_ids.push(context.member_id.clone());
        actor_ids.sort();
        for actor_id in &actor_ids {
            if tx
                .query_opt(
                    "SELECT 1 FROM yichen_server.conversation_actors a
                 JOIN yichen_server.conversation_actor_profiles p
                   ON p.workspace_id = a.workspace_id AND p.actor_id = a.actor_id
                 WHERE a.workspace_id = $1 AND a.actor_id = $2 AND p.enabled FOR SHARE OF a",
                    &[&context.workspace_id, actor_id],
                )
                .map_err(|_| ServerConversationError::database())?
                .is_none()
            {
                return Err(ServerConversationError::new(
                    ServerConversationErrorKind::AccessDenied,
                ));
            }
        }
        let thread_id = insert_conversation_group(
            &self.crypto, &mut tx, &context.workspace_id, &context.member_id,
            request.display_name.trim(), &actor_ids, request.created_at_unix_ms,
        )?;
        let result = ServerConversationGroupSummary {
            thread_id,
            display_name: request.display_name.trim().to_owned(),
            creator_member_id: context.member_id.clone(),
            member_count: u32::try_from(actor_ids.len())
                .map_err(|_| ServerConversationError::invalid())?,
            created_at_unix_ms: request.created_at_unix_ms,
        };
        result
            .validate()
            .map_err(|_| ServerConversationError::corrupt())?;
        insert_replay(
            &mut tx,
            &context.workspace_id,
            &context.member_id,
            idempotency,
            &serde_json::to_string(&result).map_err(|_| ServerConversationError::corrupt())?,
            request.created_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    pub fn dissolve_group_idempotent(
        &self,
        request: &ServerConversationGroupDissolveRequest,
        authority: ServerConversationGroupAuthority,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<
        (
            ServerConversationGroupDissolveResult,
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
            request.dissolved_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        lock_mutation(
            &mut tx,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context = load_member_context(
            &mut tx,
            &request.session,
            request.dissolved_at_unix_ms,
            true,
        )?;
        if authority == ServerConversationGroupAuthority::LocalHost {
            require_local_owner(&mut tx, &request.session)?;
        }
        let row = tx
            .query_opt(
                "SELECT g.creator_member_id, g.created_at_unix_ms, g.dissolved_at_unix_ms
             FROM yichen_server.conversation_groups g
             JOIN yichen_server.conversation_threads t
               ON t.workspace_id = g.workspace_id AND t.thread_id = g.thread_id
             WHERE g.workspace_id = $1 AND g.thread_id = $2 AND t.thread_kind = 'group'
             FOR UPDATE OF t, g",
                &[&context.workspace_id, &request.thread_id],
            )
            .map_err(|_| ServerConversationError::database())?
            .ok_or_else(|| {
                ServerConversationError::new(ServerConversationErrorKind::AccessDenied)
            })?;
        let creator: String = row.get(0);
        if authority == ServerConversationGroupAuthority::Creator && creator != context.member_id {
            return Err(ServerConversationError::new(
                ServerConversationErrorKind::AccessDenied,
            ));
        }
        prune_replays(
            &mut tx,
            &context.workspace_id,
            &context.member_id,
            idempotency,
            request.dissolved_at_unix_ms,
        )?;
        if let Some(json) = load_replay(
            &mut tx,
            &context.workspace_id,
            &context.member_id,
            idempotency,
        )? {
            let result: ServerConversationGroupDissolveResult =
                serde_json::from_str(&json).map_err(|_| ServerConversationError::corrupt())?;
            result
                .validate()
                .map_err(|_| ServerConversationError::corrupt())?;
            tx.commit()
                .map_err(|_| ServerConversationError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        ensure_replay_capacity(
            &mut tx,
            &context.workspace_id,
            &context.member_id,
            request.dissolved_at_unix_ms,
        )?;
        let dissolved_at = row
            .get::<_, Option<i64>>(2)
            .map(from_i64)
            .transpose()?
            .unwrap_or(request.dissolved_at_unix_ms.max(from_i64(row.get(1))?));
        if row.get::<_, Option<i64>>(2).is_none() {
            tx.execute("UPDATE yichen_server.conversation_groups SET dissolved_at_unix_ms = $3 WHERE workspace_id = $1 AND thread_id = $2", &[&context.workspace_id, &request.thread_id, &to_i64(dissolved_at)?])
                .map_err(|_| ServerConversationError::database())?;
            next_workspace_event_sequence(&mut tx, &context.workspace_id)?;
        }
        let result = ServerConversationGroupDissolveResult {
            thread_id: request.thread_id.clone(),
            dissolved_at_unix_ms: dissolved_at,
        };
        insert_replay(
            &mut tx,
            &context.workspace_id,
            &context.member_id,
            idempotency,
            &serde_json::to_string(&result).map_err(|_| ServerConversationError::corrupt())?,
            request.dissolved_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    /// Metadata only: managing a group never grants access to its messages or participant list.
    pub fn manage_groups(
        &self,
        request: &ServerConversationGroupsListRequest,
        authority: ServerConversationGroupAuthority,
    ) -> Result<ServerConversationGroupsPage, ServerConversationError> {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        if authority != ServerConversationGroupAuthority::LocalHost {
            return Err(ServerConversationError::new(
                ServerConversationErrorKind::AccessDenied,
            ));
        }
        let mut client = self.lock_client()?;
        load_member_context(&mut *client, &request.session, request.now_unix_ms, false)?;
        require_local_owner(&mut *client, &request.session)?;
        let rows = client
            .query(
                "SELECT g.thread_id, g.display_name, g.creator_member_id, g.created_at_unix_ms,
                (SELECT count(*) FROM yichen_server.conversation_group_members gm
                 JOIN yichen_server.conversation_actor_profiles p
                   ON p.workspace_id = gm.workspace_id AND p.actor_id = gm.actor_id AND p.enabled
                 WHERE gm.workspace_id = g.workspace_id AND gm.thread_id = g.thread_id)
             FROM yichen_server.conversation_groups g
             WHERE g.workspace_id = $1 AND g.dissolved_at_unix_ms IS NULL
               AND ($2::character(32) IS NULL OR g.thread_id > $2)
             ORDER BY g.thread_id ASC LIMIT $3",
                &[
                    &request.session.workspace_id,
                    &request.after_thread_id,
                    &(i64::from(request.limit) + 1),
                ],
            )
            .map_err(|_| ServerConversationError::database())?;
        let has_more = rows.len() > request.limit as usize;
        let groups = rows
            .iter()
            .take(request.limit as usize)
            .map(|row| {
                let summary = ServerConversationGroupSummary {
                    thread_id: row.get(0),
                    display_name: row.get(1),
                    creator_member_id: row.get(2),
                    created_at_unix_ms: from_i64(row.get(3))?,
                    member_count: u32::try_from(row.get::<_, i64>(4))
                        .map_err(|_| ServerConversationError::corrupt())?,
                };
                summary
                    .validate()
                    .map_err(|_| ServerConversationError::corrupt())?;
                Ok(summary)
            })
            .collect::<Result<Vec<_>, ServerConversationError>>()?;
        let page = ServerConversationGroupsPage {
            next_after_thread_id: has_more
                .then(|| groups.last().map(|g| g.thread_id.clone()))
                .flatten(),
            groups,
        };
        page.validate()
            .map_err(|_| ServerConversationError::corrupt())?;
        Ok(page)
    }

    pub fn thread_members(
        &self,
        request: &ServerConversationThreadMembersRequest,
    ) -> Result<ServerConversationThreadMembersPage, ServerConversationError> {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let context = load_member_context(&mut tx, &request.session, request.now_unix_ms, true)?;
        let thread = load_thread_for_member(
            &mut tx,
            &context.workspace_id,
            &request.thread_id,
            &context.member_id,
            false,
        )?;
        // Keep the group tombstone locked until the authorized participant page is captured.
        let creator_member_id = if thread.kind == ServerConversationThreadKind::Group {
            Some(tx.query_opt("SELECT creator_member_id FROM yichen_server.conversation_groups WHERE workspace_id = $1 AND thread_id = $2 AND dissolved_at_unix_ms IS NULL FOR SHARE", &[&context.workspace_id, &thread.thread_id])
                .map_err(|_| ServerConversationError::database())?.ok_or_else(|| ServerConversationError::new(ServerConversationErrorKind::AccessDenied))?.get(0))
        } else {
            None
        };
        let rows = tx.query(
            "SELECT p.actor_id, p.display_name, p.role_id, p.role_label,
                    cp.presence_state, cp.status_text, cp.updated_at_unix_ms, cp.expires_at_unix_ms,
                    cp.pixel_room_x_per_mille, cp.pixel_room_y_per_mille, cp.pixel_room_activity,
                    cp.pixel_room_furniture_id
             FROM yichen_server.conversation_actor_profiles p
             LEFT JOIN yichen_server.conversation_presence cp
               ON cp.workspace_id = p.workspace_id AND cp.member_id = p.actor_id AND cp.expires_at_unix_ms > $4
             WHERE p.workspace_id = $1 AND p.enabled
               AND ($3::character(32) IS NULL OR p.actor_id > $3)
               AND ($5 = 'public_room' OR ($5 = 'direct' AND (p.actor_id = $6 OR p.actor_id = $7))
                    OR ($5 = 'group' AND EXISTS (SELECT 1 FROM yichen_server.conversation_group_members gm
                        WHERE gm.workspace_id = p.workspace_id AND gm.thread_id = $2 AND gm.actor_id = p.actor_id)))
             ORDER BY p.actor_id ASC LIMIT $8",
            &[&context.workspace_id, &request.thread_id, &request.after_member_id, &to_i64(request.now_unix_ms)?, &thread_kind_as_str(thread.kind), &thread.direct_member_low_id, &thread.direct_member_high_id, &(i64::from(request.limit) + 1)],
        ).map_err(|_| ServerConversationError::database())?;
        let has_more = rows.len() > request.limit as usize;
        let members = rows
            .iter()
            .take(request.limit as usize)
            .map(|row| member_from_row(row, &context.member_id))
            .collect::<Result<Vec<_>, _>>()?;
        let page = ServerConversationThreadMembersPage {
            thread_id: request.thread_id.clone(),
            kind: thread.kind,
            creator_member_id,
            next_after_member_id: has_more
                .then(|| members.last().map(|m| m.member_id.clone()))
                .flatten(),
            members,
        };
        page.validate()
            .map_err(|_| ServerConversationError::corrupt())?;
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(page)
    }
}

fn require_local_owner(
    client: &mut impl GenericClient,
    session: &ServerConversationSessionRequest,
) -> Result<(), ServerConversationError> {
    let valid = client.query_opt(
        "SELECT 1 FROM yichen_server.short_sessions s
         JOIN yichen_server.members m ON m.workspace_id = s.workspace_id AND m.member_id = s.member_id
         JOIN yichen_server.owners o ON o.workspace_id = m.workspace_id AND o.person_id = m.person_id
         JOIN yichen_server.member_devices d ON d.workspace_id = m.workspace_id AND d.member_id = m.member_id
           AND d.device_id = o.device_id AND d.device_public_key = o.device_public_key AND d.status = 'allowed'
         WHERE s.workspace_id = $1 AND s.session_id = $2 AND s.member_id = $3
           AND s.device_id = o.device_id AND m.role = 'owner' AND NOT m.account_managed",
        &[&session.workspace_id, &session.session_id, &session.member_id],
    ).map_err(|_| ServerConversationError::database())?.is_some();
    if valid {
        Ok(())
    } else {
        Err(ServerConversationError::new(
            ServerConversationErrorKind::AccessDenied,
        ))
    }
}

const fn thread_kind_as_str(kind: ServerConversationThreadKind) -> &'static str {
    match kind {
        ServerConversationThreadKind::PublicRoom => "public_room",
        ServerConversationThreadKind::Direct => "direct",
        ServerConversationThreadKind::Group => "group",
    }
}
