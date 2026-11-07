use super::*;
use yichen_contracts::{
    ConversationFileAttachmentV1, ConversationFileMessageMetadataV1,
    ConversationFileMetadataPageV1, ConversationFileUploadBindingV1,
    ConversationMediaPublicationV1, ServerConversationFileMessageReceiptV1,
    ServerConversationFileMessageSendRequestV1, ServerConversationFileMessageSendResultV1,
    ServerConversationMessageReceiptRequest,
};

pub(super) fn reject_ai_file_target(
    tx: &mut impl GenericClient,
    scope: &str,
    thread: &ThreadRecord,
    sender: &str,
) -> Result<(), ServerConversationError> {
    if thread.kind != ServerConversationThreadKind::Direct {
        return Ok(());
    }
    let peer = if thread.direct_member_low_id.as_deref() == Some(sender) {
        thread.direct_member_high_id.as_deref()
    } else {
        thread.direct_member_low_id.as_deref()
    }
    .ok_or_else(ServerConversationError::invalid)?;
    if tx.query_opt("SELECT 1 FROM yichen_server.conversation_actors WHERE workspace_id=$1 AND actor_id=$2 AND actor_kind='ai'",
        &[&scope,&peer]).map_err(|_|ServerConversationError::database())?.is_some(){
        return Err(ServerConversationError::new(ServerConversationErrorKind::FilesTargetUnsupported));
    }
    Ok(())
}

pub(super) fn pin_files(
    tx: &mut Transaction<'_>,
    scope: &str,
    actor: &str,
    thread: &str,
    message: &str,
    publication: &ConversationMediaPublicationV1,
    files: &[ConversationFileAttachmentV1],
) -> Result<(), ServerConversationError> {
    yichen_contracts::conversation_file_legacy_body("", files)
        .map_err(|_| ServerConversationError::invalid())?;
    let publication_sha = personal::media_publication_sha256(publication)?;
    for (index, file) in files.iter().enumerate() {
        let row = tx.query_opt("SELECT u.upload_binding_json,s.media_ref_json
            FROM yichen_server.conversation_media_uploads u
            JOIN yichen_server.conversation_media_snapshots s ON s.workspace_id=u.workspace_id AND s.media_id=u.media_id
            WHERE u.workspace_id=$1 AND u.media_id=$2 AND u.thread_id=$3 AND u.uploader_actor_id=$4 AND u.publication_sha256=$5 FOR SHARE",
            &[&scope,&file.file_ref.file_id,&thread,&actor,&publication_sha]).map_err(|_| ServerConversationError::database())?
            .ok_or_else(|| ServerConversationError::new(ServerConversationErrorKind::AccessDenied))?;
        let saved: ConversationFileUploadBindingV1 = serde_json::from_str(&row.get::<_, String>(0))
            .map_err(|_| ServerConversationError::corrupt())?;
        let saved_ref: yichen_contracts::ConversationFileRefV1 =
            serde_json::from_str(&row.get::<_, String>(1))
                .map_err(|_| ServerConversationError::corrupt())?;
        if saved.file_ref != file.file_ref
            || saved_ref != file.file_ref
            || saved.conversation_id != thread
            || &saved.publication != publication
        {
            return Err(ServerConversationError::new(
                ServerConversationErrorKind::AccessDenied,
            ));
        }
        tx.execute("INSERT INTO yichen_server.conversation_message_media(workspace_id,message_id,media_id) VALUES($1,$2,$3)",
            &[&scope,&message,&file.file_ref.file_id]).map_err(|_| ServerConversationError::database())?;
        let json = serde_json::to_string(file).map_err(|_| ServerConversationError::invalid())?;
        tx.execute("INSERT INTO yichen_server.conversation_message_files(workspace_id,message_id,ordinal,file_attachment_json) VALUES($1,$2,$3,$4)",
            &[&scope,&message,&(index as i16),&json]).map_err(|_| ServerConversationError::database())?;
    }
    Ok(())
}

pub(super) fn load_files(
    tx: &mut impl GenericClient,
    scope: &str,
    message: &str,
) -> Result<Vec<ConversationFileAttachmentV1>, ServerConversationError> {
    let rows = tx
        .query(
            "SELECT file_attachment_json FROM yichen_server.conversation_message_files
        WHERE workspace_id=$1 AND message_id=$2 ORDER BY ordinal",
            &[&scope, &message],
        )
        .map_err(|_| ServerConversationError::database())?;
    let files = rows
        .iter()
        .map(|row| {
            let file: ConversationFileAttachmentV1 = serde_json::from_str(&row.get::<_, String>(0))
                .map_err(|_| ServerConversationError::corrupt())?;
            file.validate()
                .map_err(|_| ServerConversationError::corrupt())?;
            Ok(file)
        })
        .collect::<Result<Vec<_>, ServerConversationError>>()?;
    if files.len() > yichen_contracts::CONVERSATION_FILE_MAX_REFERENCES {
        return Err(ServerConversationError::corrupt());
    }
    Ok(files)
}

pub(super) fn metadata(
    tx: &mut impl GenericClient,
    scope: &str,
    conversation: &str,
    ids: &[String],
) -> Result<ConversationFileMetadataPageV1, ServerConversationError> {
    if ids.len() > 100
        || ids.iter().any(|id| {
            id.len() != 32
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    {
        return Err(ServerConversationError::invalid());
    }
    let mut messages = Vec::new();
    for id in ids {
        if tx.query_opt("SELECT 1 FROM yichen_server.conversation_messages WHERE workspace_id=$1 AND thread_id=$2 AND message_id=$3",
            &[&scope,&conversation,&id]).map_err(|_| ServerConversationError::database())?.is_none() {
            return Err(ServerConversationError::new(ServerConversationErrorKind::NotFound));
        }
        let files = load_files(tx, scope, id)?;
        if !files.is_empty() {
            messages.push(ConversationFileMessageMetadataV1 {
                message_id: id.clone(),
                files,
            });
        }
    }
    Ok(ConversationFileMetadataPageV1 {
        version: 1,
        conversation_id: conversation.into(),
        messages,
    })
}

impl PostgresConversationStore {
    pub fn file_metadata(
        &self,
        session: &ServerConversationSessionRequest,
        conversation: &str,
        ids: &[String],
        now: u64,
    ) -> Result<ConversationFileMetadataPageV1, ServerConversationError> {
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let context = load_member_context(&mut tx, session, now, false)?;
        load_thread_for_member(
            &mut tx,
            &context.workspace_id,
            conversation,
            &context.member_id,
            false,
        )?;
        let result = metadata(&mut tx, &context.workspace_id, conversation, ids)?;
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(result)
    }

    pub fn send_file_idempotent(
        &self,
        value: &ServerConversationFileMessageSendRequestV1,
        idempotency: &IdempotencyContext,
        expires: u64,
    ) -> Result<
        (
            ServerConversationFileMessageSendResultV1,
            IdempotencyResultOrigin,
        ),
        ServerConversationError,
    > {
        self.send_file_with_author(value, idempotency, expires, None, || Ok(()))
    }

    pub fn send_file_idempotent_native<A: PersonalConversationAdmission>(
        &self,
        value: &ServerConversationFileMessageSendRequestV1,
        idempotency: &IdempotencyContext,
        expires: u64,
        author: &PdiConversationNativeAuthor,
        admission: &A,
    ) -> Result<
        (
            ServerConversationFileMessageSendResultV1,
            IdempotencyResultOrigin,
        ),
        ServerConversationError,
    > {
        self.send_file_with_author(value, idempotency, expires, Some(author), || {
            admission.enter(author.principal())
        })
    }

    fn send_file_with_author<G>(
        &self,
        value: &ServerConversationFileMessageSendRequestV1,
        idempotency: &IdempotencyContext,
        expires: u64,
        author: Option<&PdiConversationNativeAuthor>,
        fence: impl FnOnce() -> Result<G, ServerConversationError>,
    ) -> Result<
        (
            ServerConversationFileMessageSendResultV1,
            IdempotencyResultOrigin,
        ),
        ServerConversationError,
    > {
        if value.version != 1 {
            return Err(ServerConversationError::invalid());
        }
        yichen_contracts::conversation_file_legacy_body("", &value.files)
            .map_err(|_| ServerConversationError::invalid())?;
        let (sent, origin) = self.send_idempotent_with_files(
            &value.request,
            idempotency,
            expires,
            author,
            fence,
            Some(&value.files),
        )?;
        Ok((
            ServerConversationFileMessageSendResultV1 {
                version: 1,
                thread: sent.thread,
                message: sent.message,
                files: value.files.clone(),
            },
            origin,
        ))
    }

    pub fn file_message_receipt(
        &self,
        request: &ServerConversationMessageReceiptRequest,
    ) -> Result<ServerConversationFileMessageReceiptV1, ServerConversationError> {
        let receipt = self.message_receipt(request)?;
        let result = if let Some(sent) = receipt.result {
            let page = self.file_metadata(
                &request.session,
                &sent.message.thread_id,
                &[sent.message.message_id.clone()],
                request.now_unix_ms,
            )?;
            let files = page
                .messages
                .into_iter()
                .find(|row| row.message_id == sent.message.message_id)
                .ok_or_else(ServerConversationError::corrupt)?
                .files;
            Some(ServerConversationFileMessageSendResultV1 {
                version: 1,
                thread: sent.thread,
                message: sent.message,
                files,
            })
        } else {
            None
        };
        Ok(ServerConversationFileMessageReceiptV1 {
            version: 1,
            mutation_id: receipt.mutation_id,
            request_fingerprint: receipt.request_fingerprint,
            result,
            expires_at_unix_ms: receipt.expires_at_unix_ms,
        })
    }
}
