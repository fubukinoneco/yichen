use super::*;
use yichen_contracts::{
    ConversationContentPartV1, ConversationContentV1, ConversationMediaPublicationV1,
    ConversationMediaUploadBindingV1, ServerConversationContentMessagePageV1,
    ServerConversationContentMessageReceiptV1, ServerConversationContentMessageSendRequestV1,
    ServerConversationContentMessageSendResultV1, ServerConversationContentMessageV1,
    ServerConversationMessageReceiptRequest,
};

pub(super) fn load_content(
    client: &mut impl GenericClient,
    scope: &str,
    id: &str,
    text: &str,
) -> Result<ConversationContentV1, ServerConversationError> {
    let record = client.query_opt(
        "SELECT content_json,content_sha256 FROM yichen_server.conversation_message_content WHERE workspace_id=$1 AND message_id=$2",
        &[&scope, &id],
    ).map_err(|_| ServerConversationError::database())?;
    decode_content(id, text, record.as_ref().map(|r| r.get(0)), record.as_ref().map(|r| r.get(1)))
}

fn decode_content(
    id: &str,
    text: &str,
    json: Option<&str>,
    digest: Option<&str>,
) -> Result<ConversationContentV1, ServerConversationError> {
    let content = match (json, digest) {
        (Some(json), Some(digest)) => {
            let content: ConversationContentV1 = serde_json::from_str(json)
                .map_err(|_| ServerConversationError::corrupt())?;
            if content.fingerprint().map_err(|_| ServerConversationError::corrupt())? != digest {
                return Err(ServerConversationError::corrupt());
            }
            content
        }
        (None, None) => ConversationContentV1::from_legacy_text(id, text),
        _ => return Err(ServerConversationError::corrupt()),
    };
    content
        .validate_message()
        .map_err(|_| ServerConversationError::corrupt())?;
    if content.legacy_body() != text {
        return Err(ServerConversationError::corrupt());
    }
    Ok(content)
}

/// Batch only the already authorized page. Ordinary text and pinned media both
/// use the same integrity check as the single-message receipt.
pub(super) fn load_page_content(
    tx: &mut Transaction<'_>,
    scope: &str,
    thread: &str,
    ids: &[String],
) -> Result<std::collections::BTreeMap<String, (ConversationContentV1, i64)>, ServerConversationError> {
    let mut contents = std::collections::BTreeMap::new();
    if ids.is_empty() {
        return Ok(contents);
    }
    let rows = tx.query(
        "SELECT m.message_id, m.thread_sequence, m.body_text, c.content_json, c.content_sha256
         FROM yichen_server.conversation_messages m
         LEFT JOIN yichen_server.conversation_message_content c USING (workspace_id,message_id)
         WHERE m.workspace_id=$1 AND m.thread_id=$2 AND m.message_id=ANY($3::character(32)[])",
        &[&scope, &thread, &ids],
    ).map_err(|_| ServerConversationError::database())?;
    for row in rows {
        let id: String = row.get(0);
        let content = decode_content(&id, row.get(2), row.get(3), row.get(4))?;
        contents.insert(id, (content, row.get(1)));
    }
    if contents.len() != ids.len() {
        return Err(ServerConversationError::corrupt());
    }
    Ok(contents)
}

pub(super) fn pin_content(
    tx: &mut Transaction<'_>,
    scope: &str,
    actor: &str,
    thread: &str,
    message: &str,
    publication: &ConversationMediaPublicationV1,
    content: &ConversationContentV1,
) -> Result<(), ServerConversationError> {
    content
        .validate_message()
        .map_err(|_| ServerConversationError::invalid())?;
    for part in &content.parts {
        if let ConversationContentPartV1::Attachment { attachment, .. } = part {
            let media = &attachment.media_ref;
            let publication_sha = personal::media_publication_sha256(publication)?;
            let row=tx.query_opt("SELECT u.upload_binding_json,s.media_ref_json FROM yichen_server.conversation_media_uploads u
                JOIN yichen_server.conversation_media_snapshots s ON s.workspace_id=u.workspace_id AND s.media_id=u.media_id
                WHERE u.workspace_id=$1 AND u.media_id=$2 AND u.thread_id=$3 AND u.uploader_actor_id=$4 AND u.publication_sha256=$5 FOR SHARE",
                &[&scope,&media.media_id,&thread,&actor,&publication_sha]).map_err(|_|ServerConversationError::database())?
                .ok_or_else(||ServerConversationError::new(ServerConversationErrorKind::AccessDenied))?;
            let saved: ConversationMediaUploadBindingV1 =
                serde_json::from_str(&row.get::<_, String>(0))
                    .map_err(|_| ServerConversationError::corrupt())?;
            let saved_media: yichen_contracts::ConversationMediaRefV1 =
                serde_json::from_str(&row.get::<_, String>(1))
                    .map_err(|_| ServerConversationError::corrupt())?;
            if saved_media != *media
                || saved.media_ref != *media
                || saved.conversation_id != thread
                || &saved.publication != publication
            {
                return Err(ServerConversationError::new(
                    ServerConversationErrorKind::AccessDenied,
                ));
            }
            tx.execute("INSERT INTO yichen_server.conversation_message_media (workspace_id,message_id,media_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
                &[&scope,&message,&media.media_id]).map_err(|_|ServerConversationError::database())?;
        }
    }
    let json = serde_json::to_string(content).map_err(|_| ServerConversationError::invalid())?;
    let digest = content
        .fingerprint()
        .map_err(|_| ServerConversationError::invalid())?;
    tx.execute("INSERT INTO yichen_server.conversation_message_content (workspace_id,message_id,content_json,content_sha256) VALUES($1,$2,$3,$4)",
        &[&scope,&message,&json,&digest]).map_err(|_|ServerConversationError::database())?;
    Ok(())
}

impl PostgresConversationStore {
    /// Existing local Framework ingress only. Network readers use their
    /// authenticated message or issued-delivery endpoints instead.
    pub fn framework_content_event_source(&self,workspace:&str,thread:&str,message:&str,expected_text:&str)
        ->Result<(ConversationContentV1,Vec<personal::NativeConversationMediaAuthorization>),ServerConversationError>{
        let mut client=self.lock_client()?;
        let mut tx=client.transaction().map_err(|_|ServerConversationError::database())?;
        let actor:String=tx.query_opt("SELECT actor_id FROM yichen_server.framework_connector WHERE workspace_id=$1 AND actor_id IS NOT NULL FOR SHARE",
            &[&workspace]).map_err(|_|ServerConversationError::database())?.ok_or_else(ServerConversationError::invalid)?.get(0);
        load_thread_for_member(&mut tx,workspace,thread,&actor,false)?;
        let text:String=tx.query_opt("SELECT body_text FROM yichen_server.conversation_messages WHERE workspace_id=$1 AND thread_id=$2 AND message_id=$3 FOR SHARE",
            &[&workspace,&thread,&message]).map_err(|_|ServerConversationError::database())?.ok_or_else(ServerConversationError::invalid)?.get(0);
        if text!=expected_text{return Err(ServerConversationError::invalid());}
        let content=load_content(&mut tx,workspace,message,&text)?;
        let mut media=Vec::new();
        for part in &content.parts {
            if let ConversationContentPartV1::Attachment {attachment,..}=part {
                // The local caller supplies the actual Server ID at its native
                // source fence; this readback never becomes a wire authority.
                let server_id:String=tx.query_one("SELECT server_id FROM yichen_server.workspaces WHERE workspace_id=$1",&[&workspace])
                    .map_err(|_|ServerConversationError::database())?.get(0);
                let binding=yichen_contracts::ConversationMediaTransferBindingV1::Download {binding:yichen_contracts::ConversationMediaDownloadBindingV1 {
                    version:1,scope:yichen_contracts::PdiRelayScopeV1::Server {server_id,workspace_id:workspace.into()},
                    conversation_id:thread.into(),message_id:message.into(),media_ref:attachment.media_ref.clone()}};
                personal::require_download_pin(&mut tx,workspace,&binding)?;
                media.push(personal::NativeConversationMediaAuthorization::from_current(workspace.into(),actor.clone(),binding));
            }
        }
        tx.commit().map_err(|_|ServerConversationError::database())?;
        Ok((content,media))
    }
    pub fn prepare_server_content_thread(
        &self,
        request: &yichen_contracts::ServerConversationContentPrepareRequestV1,
    ) -> Result<yichen_contracts::ServerConversationContentPrepareResultV1, ServerConversationError>
    {
        self.prepare_server_attachment_thread(request,false)
    }

    pub fn prepare_server_file_thread(&self,request:&yichen_contracts::ServerConversationContentPrepareRequestV1)
        ->Result<yichen_contracts::ServerConversationContentPrepareResultV1,ServerConversationError>{
        self.prepare_server_attachment_thread(request,true)
    }

    fn prepare_server_attachment_thread(&self,request:&yichen_contracts::ServerConversationContentPrepareRequestV1,files_only:bool)
        ->Result<yichen_contracts::ServerConversationContentPrepareResultV1,ServerConversationError>{
        request
            .session
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        request
            .target
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        if request.version != 1
            || request.mutation_id.len() != 32
            || !request
                .mutation_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || request.now_unix_ms == 0
        {
            return Err(ServerConversationError::invalid());
        }
        let fingerprint = yichen_contracts::pdi_relay_canonical_sha256(&(
            "yichen.conversation.content.prepare.v1",
            &request.target,
        ))
        .map_err(|_| ServerConversationError::invalid())?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let context = load_member_context(&mut tx, &request.session, request.now_unix_ms, true)?;
        if matches!(request.target, ServerConversationMessageTarget::DirectThread { .. }) {
            sessions::require_server_source(&mut tx, &request.session, request.now_unix_ms)?;
        }
        tx.query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
            &[&format!(
                "content.prepare:{}:{}:{}",
                context.workspace_id, context.member_id, request.mutation_id
            )],
        )
        .map_err(|_| ServerConversationError::database())?;
        if let Some(row)=tx.query_opt("SELECT target_fingerprint,thread_id FROM yichen_server.conversation_content_preparations WHERE workspace_id=$1 AND actor_id=$2 AND mutation_id=$3",
            &[&context.workspace_id,&context.member_id,&request.mutation_id]).map_err(|_|ServerConversationError::database())? {
            if row.get::<_,String>(0)!=fingerprint {return Err(ServerConversationError::new(ServerConversationErrorKind::IdempotencyConflict));}
            let id:String=row.get(1);let thread=load_thread_for_member(&mut tx,&context.workspace_id,&id,&context.member_id,true)?;
            if files_only {files::reject_ai_file_target(&mut tx,&context.workspace_id,&thread,&context.member_id)?;}
            tx.commit().map_err(|_|ServerConversationError::database())?;
            return Ok(yichen_contracts::ServerConversationContentPrepareResultV1 {version:1,thread_id:id});
        }
        let thread = resolve_send_thread(
            &self.crypto,
            &mut tx,
            &context,
            &request.target,
            request.now_unix_ms,
        )?;
        if files_only {files::reject_ai_file_target(&mut tx,&context.workspace_id,&thread,&context.member_id)?;}
        tx.execute("INSERT INTO yichen_server.conversation_content_preparations(workspace_id,actor_id,mutation_id,target_fingerprint,thread_id) VALUES($1,$2,$3,$4,$5)",
            &[&context.workspace_id,&context.member_id,&request.mutation_id,&fingerprint,&thread.thread_id]).map_err(|_|ServerConversationError::database())?;
        tx.commit().map_err(|_| {
            ServerConversationError::new(ServerConversationErrorKind::OutcomeUnknown)
        })?;
        Ok(yichen_contracts::ServerConversationContentPrepareResultV1 {
            version: 1,
            thread_id: thread.thread_id,
        })
    }

    pub fn content_messages(
        &self,
        request: &ServerConversationMessagesRequest,
    ) -> Result<ServerConversationContentMessagePageV1, ServerConversationError> {
        self.content_messages_with_parts(request).map(|(page, _)| page)
    }

    pub fn content_messages_with_parts(
        &self,
        request: &ServerConversationMessagesRequest,
    ) -> Result<(ServerConversationContentMessagePageV1, ConversationMessageParts), ServerConversationError> {
        request.validate().map_err(|_| ServerConversationError::invalid())?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let (workspace, page) = Self::admitted_messages(&mut tx, request)?;
        let ids: Vec<_> = page.messages.iter().map(|message| message.message_id.clone()).collect();
        let mut contents = load_page_content(&mut tx, &workspace, &page.thread_id, &ids)?;
        let mut messages = page
            .messages
            .into_iter()
            .map(|message| {
                let (content, sequence) = contents.remove(&message.message_id)
                    .ok_or_else(ServerConversationError::corrupt)?;
                if sequence != to_i64(message.thread_sequence)? || content.legacy_body() != message.body_text {
                    return Err(ServerConversationError::corrupt());
                }
                Ok(ServerConversationContentMessageV1 { message, content })
            })
            .collect::<Result<Vec<_>, ServerConversationError>>()?;
        let mut next = page.next_before_thread_sequence;
        loop {
            let value = ServerConversationContentMessagePageV1 {
                version: 1,
                thread_id: page.thread_id.clone(),
                messages: messages.clone(),
                next_before_thread_sequence: next,
            };
            if serde_json::to_vec(&value)
                .map_err(|_| ServerConversationError::corrupt())?
                .len()
                <= WORKSPACE_REMOTE_CAPABILITY_MAX_RESULT_BYTES.saturating_sub(4096)
            {
                let ai_ids: Vec<_> = value.messages.iter()
                    .filter(|row| matches!(row.message.author_role_id.as_str(), "framework" | "guest_framework"))
                    .map(|row| row.message.message_id.clone())
                    .collect();
                let parts = publication::load_message_parts(&mut tx, &workspace, &value.thread_id, &ai_ids)?;
                tx.commit()
                    .map_err(|_| ServerConversationError::database())?;
                return Ok((value, parts));
            }
            if messages.len() <= 1 {
                return Err(ServerConversationError::corrupt());
            }
            messages.remove(0);
            next = messages
                .first()
                .map(|message| message.message.thread_sequence);
        }
    }

    pub fn send_content_idempotent(
        &self,
        request: &ServerConversationContentMessageSendRequestV1,
        idempotency: &IdempotencyContext,
        expires: u64,
    ) -> Result<
        (
            ServerConversationContentMessageSendResultV1,
            IdempotencyResultOrigin,
        ),
        ServerConversationError,
    > {
        self.send_content_with_author(request, idempotency, expires, None, || Ok(()))
    }
    pub fn send_content_idempotent_native<A: PersonalConversationAdmission>(
        &self,
        request: &ServerConversationContentMessageSendRequestV1,
        idempotency: &IdempotencyContext,
        expires: u64,
        author: &PdiConversationNativeAuthor,
        admission: &A,
    ) -> Result<
        (
            ServerConversationContentMessageSendResultV1,
            IdempotencyResultOrigin,
        ),
        ServerConversationError,
    > {
        self.send_content_with_author(request, idempotency, expires, Some(author), || {
            admission.enter(author.principal())
        })
    }
    fn send_content_with_author<G>(
        &self,
        value: &ServerConversationContentMessageSendRequestV1,
        idempotency: &IdempotencyContext,
        expires: u64,
        native: Option<&PdiConversationNativeAuthor>,
        fence: impl FnOnce() -> Result<G, ServerConversationError>,
    ) -> Result<
        (
            ServerConversationContentMessageSendResultV1,
            IdempotencyResultOrigin,
        ),
        ServerConversationError,
    > {
        value
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        let request = &value.request;
        validate_idempotency(
            idempotency,
            &request.mutation_id,
            request.created_at_unix_ms,
            expires,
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
        if matches!(request.target, ServerConversationMessageTarget::DirectThread { .. }) {
            sessions::require_server_source(&mut tx, &request.session, request.created_at_unix_ms)?;
        }
        prune_replays(
            &mut tx,
            &context.workspace_id,
            &context.member_id,
            idempotency,
            request.created_at_unix_ms,
        )?;
        if let Some(saved) = load_replay(
            &mut tx,
            &context.workspace_id,
            &context.member_id,
            idempotency,
        )? {
            let result: ServerConversationContentMessageSendResultV1 = serde_json::from_str(&saved)
                .map_err(|_| {
                    ServerConversationError::new(ServerConversationErrorKind::IdempotencyConflict)
                })?;
            result
                .message
                .validate()
                .map_err(|_| ServerConversationError::corrupt())?;
            let _guard = fence()?;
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
        let thread = resolve_send_thread(
            &self.crypto,
            &mut tx,
            &context,
            &request.target,
            request.created_at_unix_ms,
        )?;
        self.check_direct_ai_send(&mut tx,&context.workspace_id,&thread,&context.member_id)?;
        if let Some(reply) = &request.reply_to_message_id {
            ensure_reply_in_thread(&mut tx, &thread.thread_id, reply)?;
        }
        let origin = native
            .map(|author| {
                author.validate_current(&mut tx, &request.session, request.created_at_unix_ms)
            })
            .transpose()?;
        let message = insert_thread_message_with_origin(
            &self.crypto,
            &mut tx,
            &context,
            &thread,
            request.reply_to_message_id.clone(),
            request.body_text.clone(),
            request.created_at_unix_ms,
            origin.as_deref(),
        )?;
        pin_content(
            &mut tx,
            &context.workspace_id,
            &context.member_id,
            &thread.thread_id,
            &message.message_id,
            &ConversationMediaPublicationV1::Human {
                mutation_id: request.mutation_id.clone(),
            },
            &value.content,
        )?;
        let last:i64=tx.query_one("SELECT COALESCE((SELECT last_read_thread_sequence FROM yichen_server.conversation_read_cursors WHERE workspace_id=$1 AND thread_id=$2 AND member_id=$3),0)",
            &[&context.workspace_id,&thread.thread_id,&context.member_id]).map_err(|_|ServerConversationError::database())?.get(0);
        let summary = summary_after_send(&mut tx, &thread, &context, &message, from_i64(last)?)?;
        let result = ServerConversationContentMessageSendResultV1 {
            version: 1,
            thread: summary,
            message: ServerConversationContentMessageV1 {
                message,
                content: value.content.clone(),
            },
        };
        insert_replay(
            &mut tx,
            &context.workspace_id,
            &context.member_id,
            idempotency,
            &serde_json::to_string(&result).map_err(|_| ServerConversationError::invalid())?,
            request.created_at_unix_ms,
            expires,
        )?;
        let _guard = fence()?;
        tx.commit().map_err(|_| {
            ServerConversationError::new(ServerConversationErrorKind::OutcomeUnknown)
        })?;
        if let Some(body) = crate::live_conversation::server_message_body(
            &context.workspace_id,
            &result.message.message,
            "user",
        ) {
            crate::live_conversation::publish_committed_body(&context.workspace_id, body);
        }
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    pub fn content_message_receipt(
        &self,
        request: &ServerConversationMessageReceiptRequest,
    ) -> Result<ServerConversationContentMessageReceiptV1, ServerConversationError> {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let context = load_member_context(&mut tx, &request.session, request.now_unix_ms, false)?;
        let mut result = ServerConversationContentMessageReceiptV1 {
            version: 1,
            mutation_id: request.mutation_id.clone(),
            request_fingerprint: request.request_fingerprint.clone(),
            result: None,
            expires_at_unix_ms: None,
        };
        if let Some(row)=tx.query_opt("SELECT request_fingerprint,operation,result_json,expires_at_unix_ms FROM yichen_server.remote_capability_replays WHERE workspace_id=$1 AND member_id=$2 AND idempotency_key=$3 AND expires_at_unix_ms>$4",
            &[&context.workspace_id,&context.member_id,&request.mutation_id,&to_i64(request.now_unix_ms)?]).map_err(|_|ServerConversationError::database())? {
            if row.get::<_,String>(0)!=request.request_fingerprint || row.get::<_,String>(1)!=WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION {
                return Err(ServerConversationError::new(ServerConversationErrorKind::IdempotencyConflict));
            }
            let saved:ServerConversationContentMessageSendResultV1=serde_json::from_str(&row.get::<_,String>(2)).map_err(|_|ServerConversationError::new(ServerConversationErrorKind::IdempotencyConflict))?;
            saved.message.validate().map_err(|_|ServerConversationError::corrupt())?;
            if saved.message.message.author_member_id!=context.member_id {return Err(ServerConversationError::corrupt());}
            result.result=Some(saved);result.expires_at_unix_ms=Some(from_i64(row.get(3))?);
        }
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(result)
    }

    /// Existing native Framework outbox only; never registered as a remote management action.
    pub fn publish_framework_content_with_live_body(
        &self,
        workspace: &str,
        thread_id: &str,
        response_id: &str,
        content: &ConversationContentV1,
        now: u64,
        live_body: bool,
    ) -> Result<String, ServerConversationError> {
        content
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        if response_id.is_empty() || response_id.len() > 256 || now == 0 {
            return Err(ServerConversationError::invalid());
        }
        let digest = content
            .fingerprint()
            .map_err(|_| ServerConversationError::invalid())?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let row=tx.query_opt("SELECT actor_id,display_name FROM yichen_server.framework_connector WHERE workspace_id=$1 AND actor_id IS NOT NULL FOR UPDATE",&[&workspace])
            .map_err(|_|ServerConversationError::database())?.ok_or_else(ServerConversationError::invalid)?;
        let context = ConversationMemberContext {
            workspace_id: workspace.into(),
            member_id: row.get(0),
            display_name: row.get(1),
            role_id: "framework".into(),
            role_label: "Beichen".into(),
            role_kind: ServerRoleKind::Custom,
        };
        let mut thread =
            load_thread_for_member(&mut tx, workspace, thread_id, &context.member_id, true)?;
        if let Some(row)=tx.query_opt("SELECT r.request_fingerprint,r.message_id,m.thread_id FROM yichen_server.conversation_content_publications r JOIN yichen_server.conversation_messages m ON m.workspace_id=r.workspace_id AND m.message_id=r.message_id WHERE r.workspace_id=$1 AND r.actor_id=$2 AND r.publication_id=$3",
            &[&workspace,&context.member_id,&response_id]).map_err(|_|ServerConversationError::database())? {
            if row.get::<_,String>(0)!=digest || row.get::<_,String>(2)!=thread_id {return Err(ServerConversationError::new(ServerConversationErrorKind::IdempotencyConflict));}
            return Ok(row.get(1));
        }
        if tx.query_opt("SELECT 1 FROM yichen_server.framework_reply_receipts WHERE workspace_id=$1 AND response_id=$2",&[&workspace,&response_id]).map_err(|_|ServerConversationError::database())?.is_some() {
            return Err(ServerConversationError::new(ServerConversationErrorKind::IdempotencyConflict));
        }
        let mut published = Vec::new();
        let mut live = Vec::new();
        for segment in content
            .message_segments()
            .map_err(|_| ServerConversationError::invalid())?
        {
            let message = insert_thread_message(
                &self.crypto,
                &mut tx,
                &context,
                &thread,
                None,
                segment.legacy_body(),
                now,
            )?;
            pin_content(
                &mut tx,
                workspace,
                &context.member_id,
                thread_id,
                &message.message_id,
                &ConversationMediaPublicationV1::NativeReply {
                    response_id: response_id.into(),
                },
                &segment,
            )?;
            if live_body
                && let Some(body) =
                    crate::live_conversation::server_message_body(workspace, &message, "assistant")
            {
                live.push(body);
            }
            published.push(message.message_id);
            thread.latest_thread_sequence = message.thread_sequence;
        }
        publication::record(&mut tx, &self.crypto, workspace, thread_id, &context.member_id, &published)?;
        let first = published.into_iter().next().ok_or_else(ServerConversationError::invalid)?;
        tx.execute("INSERT INTO yichen_server.framework_reply_receipts(workspace_id,response_id,message_id) VALUES($1,$2,$3)",&[&workspace,&response_id,&first]).map_err(|_|ServerConversationError::database())?;
        tx.execute("INSERT INTO yichen_server.conversation_content_publications(workspace_id,actor_id,publication_id,request_fingerprint,message_id) VALUES($1,$2,$3,$4,$5)",
            &[&workspace,&context.member_id,&response_id,&digest,&first]).map_err(|_|ServerConversationError::database())?;
        tx.commit().map_err(|_| {
            ServerConversationError::new(ServerConversationErrorKind::OutcomeUnknown)
        })?;
        for body in live {
            crate::live_conversation::publish_committed_body(workspace, body);
        }
        Ok(first)
    }
}
