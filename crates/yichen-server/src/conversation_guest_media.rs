use super::*;
use yichen_contracts::{
    ConversationContentV1, ConversationGuestMediaPublishRequestV1,
    ConversationGuestMediaReceiptRequestV1, ConversationGuestMediaSourceRequestV1,
    ConversationGuestMediaSourceV1, ConversationMediaPublicationV1,
    ConversationMediaTransferBindingV1, PdiRelayScopeV1,
};

impl PostgresConversationStore {
    /// Read only one original pull-issued event. This is not Human history
    /// access and cannot be selected using a caller-supplied identity flag.
    pub fn guest_media_event_source(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ConversationGuestMediaSourceRequestV1,
        now: u64,
    ) -> Result<ConversationGuestMediaSourceV1, ServerConversationError> {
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
        if guest.actor.actor_id != request.actor_id || !guest.actor.enabled {
            return Err(relay_denied());
        }
        let text = issued_message(
            &mut tx,
            &caller.member.workspace_id,
            &guest,
            &request.conversation_id,
            &request.message_id,
            Some(request.workspace_event_sequence),
        )?;
        let content = super::super::content::load_content(
            &mut tx,
            &caller.member.workspace_id,
            &request.message_id,
            &text,
        )?;
        let result = ConversationGuestMediaSourceV1 {
            version: 1,
            request: request.clone(),
            content,
        };
        result
            .validate()
            .map_err(|_| ServerConversationError::corrupt())?;
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(result)
    }

    pub fn publish_guest_media_idempotent(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ConversationGuestMediaPublishRequestV1,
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
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        self.publish_guest_ai_content_idempotent(
            session,
            &request.legacy_request(),
            Some(&request.content),
            now,
            idempotency,
            replay_expires,
        )
    }

    /// Unknown publication recovery reads immutable business evidence. It does
    /// not execute or renew the publication, even when a receipt is absent.
    pub fn guest_media_publication_receipt(
        &self,
        session: &ServerConversationSessionRequest,
        request: &ConversationGuestMediaReceiptRequestV1,
        now: u64,
    ) -> Result<Option<ServerConversationGuestAiPublishResult>, ServerConversationError> {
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
        if guest.actor.actor_id != request.actor_id {
            return Err(relay_denied());
        }
        accepted_reply_thread(&mut tx, &caller, &guest, &request.conversation_id)?;
        let result=if let Some(row)=tx.query_opt("SELECT m.message_id,m.thread_id,m.body_text,c.content_sha256 FROM yichen_server.conversation_guest_ai_reply_receipts r JOIN yichen_server.conversation_messages m ON m.workspace_id=r.workspace_id AND m.message_id=r.message_id LEFT JOIN yichen_server.conversation_message_content c ON c.workspace_id=m.workspace_id AND c.message_id=m.message_id WHERE r.workspace_id=$1 AND r.actor_id=$2 AND r.publication_id=$3 FOR SHARE OF r,m",
            &[&caller.member.workspace_id,&guest.actor.actor_id,&request.publication_id]).map_err(|_|ServerConversationError::database())? {
            if row.get::<_,String>(1)!=request.conversation_id || row.get::<_,Option<String>>(3).as_deref()!=Some(request.content_sha256.as_str()) {
                return Err(ServerConversationError::new(ServerConversationErrorKind::IdempotencyConflict));
            }
            // The saved digest alone is not authority for corrupt content.
            let content=super::super::content::load_content(&mut tx,&caller.member.workspace_id,&row.get::<_,String>(0),&row.get::<_,String>(2))?;
            if content.fingerprint().map_err(|_|ServerConversationError::corrupt())?!=request.content_sha256 {return Err(ServerConversationError::corrupt());}
            Some(ServerConversationGuestAiPublishResult {message_id:row.get(0)})
        } else {None};
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(result)
    }

    pub(in crate::conversation) fn authorize_guest_media(
        &self,
        session: &ServerConversationSessionRequest,
        binding: &ConversationMediaTransferBindingV1,
        now: u64,
    ) -> Result<super::super::personal::NativeConversationMediaAuthorization, ServerConversationError>
    {
        binding
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        let PdiRelayScopeV1::Server {
            server_id,
            workspace_id,
        } = binding.scope()
        else {
            return Err(relay_denied());
        };
        if workspace_id != &session.workspace_id {
            return Err(relay_denied());
        }
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let caller = relay_session(
            &mut tx,
            session,
            now,
            if binding.is_upload() {
                "conversation.write"
            } else {
                "conversation.read"
            },
            true,
        )?;
        lock_relay(&mut tx, &caller)?;
        let actual_server: String = tx
            .query_one(
                "SELECT server_id FROM yichen_server.workspaces WHERE workspace_id=$1",
                &[&workspace_id],
            )
            .map_err(|_| ServerConversationError::database())?
            .get(0);
        if &actual_server != server_id {
            return Err(relay_denied());
        }
        let source:String=tx.query_opt("SELECT source_workspace_id FROM yichen_server.conversation_guest_ai WHERE workspace_id=$1 AND owner_member_id=$2",
            &[&workspace_id,&caller.member.member_id]).map_err(|_|ServerConversationError::database())?.ok_or_else(relay_denied)?.get(0);
        let guest = registered_guest(&mut tx, &caller, &source)?.ok_or_else(relay_denied)?;
        match binding {
            ConversationMediaTransferBindingV1::Upload { binding } => {
                let ConversationMediaPublicationV1::GuestReply {
                    source_workspace_id,
                    actor_id,
                    ..
                } = &binding.publication
                else {
                    return Err(relay_denied());
                };
                if source_workspace_id != &source || actor_id != &guest.actor.actor_id {
                    return Err(relay_denied());
                }
                // OFF closes new intake, not the already accepted original reply.
                accepted_reply_thread(&mut tx, &caller, &guest, &binding.conversation_id)?;
            }
            ConversationMediaTransferBindingV1::Download { binding } => {
                if !guest.actor.enabled {
                    return Err(relay_denied());
                }
                issued_message(
                    &mut tx,
                    workspace_id,
                    &guest,
                    &binding.conversation_id,
                    &binding.message_id,
                    None,
                )?;
                super::super::personal::require_download_pin(
                    &mut tx,
                    workspace_id,
                    &ConversationMediaTransferBindingV1::Download {
                        binding: binding.clone(),
                    },
                )?;
            }
            _ => return Err(relay_denied()), // Ordinary files remain Human-only.
        }
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(
            super::super::personal::NativeConversationMediaAuthorization::from_current(
                workspace_id.clone(),
                guest.actor.actor_id,
                binding.clone(),
            ),
        )
    }
}

fn issued_message(
    tx: &mut Transaction<'_>,
    workspace: &str,
    guest: &RegisteredGuest,
    thread: &str,
    message: &str,
    sequence: Option<u64>,
) -> Result<String, ServerConversationError> {
    let record = load_thread_for_member(tx, workspace, thread, &guest.actor.actor_id, false)?;
    require_human_direct_peer(tx, workspace, &record, &guest.actor.actor_id)?;
    let row=tx.query_opt("SELECT m.body_text,d.workspace_event_sequence FROM yichen_server.conversation_guest_ai_deliveries d JOIN yichen_server.conversation_messages m ON m.workspace_id=d.workspace_id AND m.message_id=d.message_id AND m.thread_id=d.thread_id AND m.workspace_event_sequence=d.workspace_event_sequence WHERE d.workspace_id=$1 AND d.actor_id=$2 AND d.thread_id=$3 AND d.message_id=$4 AND m.author_member_id<>$2 FOR SHARE OF d,m",
        &[&workspace,&guest.actor.actor_id,&thread,&message]).map_err(|_|ServerConversationError::database())?.ok_or_else(relay_denied)?;
    if sequence.is_some_and(|sequence| from_i64(row.get(1)).ok() != Some(sequence)) {
        return Err(relay_denied());
    }
    Ok(row.get(0))
}

pub(super) fn accepted_reply_thread(
    tx: &mut Transaction<'_>,
    caller: &RelaySession,
    guest: &RegisteredGuest,
    thread: &str,
) -> Result<ThreadRecord, ServerConversationError> {
    if tx.query_opt("SELECT 1 FROM yichen_server.conversation_guest_ai_accepted_threads WHERE workspace_id=$1 AND actor_id=$2 AND thread_id=$3 FOR SHARE",
        &[&caller.member.workspace_id,&guest.actor.actor_id,&thread]).map_err(|_|ServerConversationError::database())?.is_none() {return Err(relay_denied());}
    let record = load_thread_for_member(
        tx,
        &caller.member.workspace_id,
        thread,
        &guest.actor.actor_id,
        true,
    )?;
    require_human_direct_peer(
        tx,
        &caller.member.workspace_id,
        &record,
        &guest.actor.actor_id,
    )?;
    Ok(record)
}

pub(super) fn require_same_content(
    tx: &mut Transaction<'_>,
    workspace: &str,
    message: &str,
    text: &str,
    expected: Option<&ConversationContentV1>,
) -> Result<(), ServerConversationError> {
    let has_content=tx.query_opt("SELECT 1 FROM yichen_server.conversation_message_content WHERE workspace_id=$1 AND message_id=$2",&[&workspace,&message])
        .map_err(|_|ServerConversationError::database())?.is_some();
    let same = match expected {
        Some(expected) if has_content => {
            super::super::content::load_content(tx, workspace, message, text)? == *expected
        }
        None => !has_content,
        _ => false,
    };
    if !same {
        return Err(ServerConversationError::new(
            ServerConversationErrorKind::IdempotencyConflict,
        ));
    }
    Ok(())
}
