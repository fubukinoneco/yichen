use super::*;
use yichen_contracts::{
    ConversationMediaPublicationV1, ConversationMediaTransferBindingV1,
    PdiRelayScopeV1, TransferCommitReceipt,
};

/// A native current-admission result, never a deserialized authority flag.
/// Callers must recapture it under the existing effect fence for every byte and
/// finish boundary. It is not a transferable or renewable permission ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeConversationMediaAuthorization {
    scope_id: String,
    actor_id: String,
    binding: ConversationMediaTransferBindingV1,
}
impl NativeConversationMediaAuthorization {
    pub fn scope_id(&self) -> &str {
        &self.scope_id
    }
    pub fn actor_id(&self) -> &str {
        &self.actor_id
    }
    pub fn binding(&self) -> &ConversationMediaTransferBindingV1 {
        &self.binding
    }
    pub(in crate::conversation) fn from_current(
        scope_id: String,
        actor_id: String,
        binding: ConversationMediaTransferBindingV1,
    ) -> Self {
        Self {
            scope_id,
            actor_id,
            binding,
        }
    }
}

impl PostgresConversationStore {
    /// Only the existing native outbox adapter calls this. Wire authorities
    /// reject NativeReply, including remote members named owner/admin.
    pub fn authorize_framework_media(
        &self,
        workspace: &str,
        thread_id: &str,
        binding: &ConversationMediaTransferBindingV1,
        now: u64,
    ) -> Result<NativeConversationMediaAuthorization, ServerConversationError> {
        binding
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        if now == 0
            || binding.conversation_id() != thread_id
            || !matches!(binding.scope(),PdiRelayScopeV1::Server {workspace_id,..} if workspace_id==workspace)
            || !matches!(binding,ConversationMediaTransferBindingV1::Upload {binding} if matches!(binding.publication,ConversationMediaPublicationV1::NativeReply {..}))
        {
            return Err(personal_denied());
        }
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let actor:String=tx.query_opt("SELECT actor_id FROM yichen_server.framework_connector WHERE workspace_id=$1 AND actor_id IS NOT NULL FOR SHARE",&[&workspace])
            .map_err(|_|ServerConversationError::database())?.ok_or_else(personal_denied)?.get(0);
        load_thread_for_member(&mut tx, workspace, thread_id, &actor, true)?;
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(NativeConversationMediaAuthorization::from_current(
            workspace.into(),
            actor,
            binding.clone(),
        ))
    }

    /// NativeFramework's local AI branch only; remote upload authorities keep
    /// rejecting NativeReply and cannot substitute their Human membership.
    pub fn authorize_personal_native_ai_media<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        event_id: &str,
        binding: &ConversationMediaTransferBindingV1,
        now: u64,
    ) -> Result<NativeConversationMediaAuthorization, ServerConversationError> {
        binding.validate().map_err(|_| ServerConversationError::invalid())?;
        if principal.device_id() != principal.host().device_id()
            || principal.source_workspace_id() != principal.host().source_workspace_id()
            || !identifier(event_id, 256)
            || !matches!(binding.scope(),PdiRelayScopeV1::Personal {workspace_id}
                if workspace_id==principal.host.source_workspace_id())
            || !matches!(binding,ConversationMediaTransferBindingV1::Upload {binding}
                if matches!(binding.publication,ConversationMediaPublicationV1::NativeReply {..}))
        {
            return Err(personal_denied());
        }
        self.personal_transaction(principal, admission, now, |tx, context| {
            let actor = super::relay::registered_personal_ai(tx, context, principal, false)?;
            super::relay::confirmed_personal_ai_event(tx, context, &actor, event_id, binding.conversation_id())?;
            super::relay::personal_ai_reply_thread(tx, context, &actor, binding.conversation_id())?;
            Ok(NativeConversationMediaAuthorization::from_current(
                context.scope_id.clone(), actor, binding.clone(),
            ))
        })
    }

    pub fn authorize_server_media(
        &self,
        session: &ServerConversationSessionRequest,
        binding: &ConversationMediaTransferBindingV1,
        now: u64,
    ) -> Result<NativeConversationMediaAuthorization, ServerConversationError> {
        binding
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        if matches!(
            binding,
            ConversationMediaTransferBindingV1::FrameworkDownload { .. }
        ) {
            return Err(personal_denied());
        }
        session
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        if !matches!(binding.scope(),PdiRelayScopeV1::Server {workspace_id,..} if workspace_id==&session.workspace_id)
        {
            return Err(personal_denied());
        }
        if matches!(binding,ConversationMediaTransferBindingV1::Upload {binding} if matches!(binding.publication,ConversationMediaPublicationV1::GuestReply {..})) {
            return self.authorize_guest_media(session,binding,now);
        }
        let upload = binding.is_upload();
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        let context = load_member_context(&mut tx, session, now, upload)?;
        if matches!(binding,ConversationMediaTransferBindingV1::Download {..})
            && find_thread_for_member(&mut tx,&context.workspace_id,binding.conversation_id(),&context.member_id,false)?.is_none() {
            drop(tx);
            drop(client);
            return self.authorize_guest_media(session,binding,now);
        }
        load_thread_for_member(
            &mut tx,
            &context.workspace_id,
            binding.conversation_id(),
            &context.member_id,
            upload,
        )?;
        if let ConversationMediaTransferBindingV1::Upload { binding } = binding {
            if !matches!(
                binding.publication,
                ConversationMediaPublicationV1::Human { .. }
            ) {
                return Err(personal_denied());
            }
        }
        require_download_pin(&mut tx, &context.workspace_id, binding)?;
        tx.commit()
            .map_err(|_| ServerConversationError::database())?;
        Ok(NativeConversationMediaAuthorization::from_current(
            context.workspace_id,
            context.member_id,
            binding.clone(),
        ))
    }

    pub fn authorize_personal_media<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        binding: &ConversationMediaTransferBindingV1,
        now: u64,
    ) -> Result<NativeConversationMediaAuthorization, ServerConversationError> {
        binding
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        if matches!(
            binding,
            ConversationMediaTransferBindingV1::FrameworkDownload { .. }
        ) {
            return Err(personal_denied());
        }
        if !matches!(binding.scope(),PdiRelayScopeV1::Personal {workspace_id} if workspace_id==principal.host.source_workspace_id())
        {
            return Err(personal_denied());
        }
        if let ConversationMediaTransferBindingV1::Upload { binding } = binding {
            if !matches!(
                binding.publication,
                ConversationMediaPublicationV1::Human { .. }
            ) {
                return Err(personal_denied());
            }
        }
        self.personal_transaction(principal, admission, now, |tx, context| {
            let actor = if matches!(binding, ConversationMediaTransferBindingV1::Download { .. })
                && find_thread_for_member(
                    tx,
                    &context.scope_id,
                    binding.conversation_id(),
                    &context.human_actor_id,
                    false,
                )?
                .is_none()
            {
                // Only absent Human membership selects the same source's AI.
                let actor = pdi_relay::personal_media_download_actor(
                    tx,
                    principal,
                    binding.scope(),
                    now,
                )?;
                load_thread_for_member(
                    tx,
                    &context.scope_id,
                    binding.conversation_id(),
                    &actor,
                    false,
                )?;
                actor
            } else {
                load_personal_thread(
                    tx,
                    context,
                    binding.conversation_id(),
                    binding.is_upload(),
                )?;
                context.human_actor_id.clone()
            };
            require_download_pin(tx, &context.scope_id, binding)?;
            Ok(NativeConversationMediaAuthorization::from_current(
                context.scope_id.clone(),
                actor,
                binding.clone(),
            ))
        })
    }

    pub fn register_media_snapshot(
        &self,
        authority: &NativeConversationMediaAuthorization,
        receipt: &TransferCommitReceipt,
        now: u64,
    ) -> Result<(), ServerConversationError> {
        let (publication,conversation_id,binding_json,media_json)=match &authority.binding {
            ConversationMediaTransferBindingV1::Upload {binding} => (&binding.publication,&binding.conversation_id,
                serde_json::to_string(binding),serde_json::to_string(&binding.media_ref)),
            ConversationMediaTransferBindingV1::FileUpload {binding} => (&binding.publication,&binding.conversation_id,
                serde_json::to_string(binding),serde_json::to_string(&binding.file_ref)),
            _=>return Err(personal_denied()),
        };
        authority
            .binding
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        let media = authority.binding.blob_ref();
        if receipt.object
            != authority
                .binding
                .object()
                .map_err(|_| ServerConversationError::invalid())?
            || receipt.size_bytes != media.byte_length()
            || receipt.sha256 != media.sha256()
            || now == 0
            || receipt.receipt_id.is_empty()
        {
            return Err(ServerConversationError::invalid());
        }
        let binding_json = binding_json.map_err(|_| ServerConversationError::invalid())?;
        let publication_sha = media_publication_sha256(publication)?;
        let media_json = media_json.map_err(|_| ServerConversationError::invalid())?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        tx.execute("INSERT INTO yichen_server.conversation_media_snapshots
            (workspace_id,media_id,media_ref_json,completed_at_unix_ms) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
            &[&authority.scope_id,&media.id(),&media_json,&to_i64(now)?]).map_err(|_|ServerConversationError::database())?;
        tx.execute("INSERT INTO yichen_server.conversation_media_uploads
            (workspace_id,media_id,thread_id,uploader_actor_id,publication_sha256,upload_binding_json,transfer_receipt_id,completed_at_unix_ms)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT DO NOTHING",&[&authority.scope_id,&media.id(),conversation_id,
                &authority.actor_id,&publication_sha,&binding_json,&receipt.receipt_id,&to_i64(now)?]).map_err(|_|ServerConversationError::database())?;
        verify_snapshot_row(&mut tx, authority)?;
        tx.commit()
            .map_err(|_| ServerConversationError::new(ServerConversationErrorKind::OutcomeUnknown))
    }

    pub fn verify_media_snapshot(
        &self,
        authority: &NativeConversationMediaAuthorization,
    ) -> Result<(), ServerConversationError> {
        let mut client = self.lock_client()?;
        verify_snapshot_row(&mut *client, authority)
    }
}

pub(in crate::conversation) fn require_download_pin(
    tx: &mut impl GenericClient,
    scope_id: &str,
    binding: &ConversationMediaTransferBindingV1,
) -> Result<(), ServerConversationError> {
    let (message,conversation,expected)=match binding {
        ConversationMediaTransferBindingV1::Download {binding} => (&binding.message_id,&binding.conversation_id,serde_json::to_value(&binding.media_ref)),
        ConversationMediaTransferBindingV1::FileDownload {binding} => (&binding.message_id,&binding.conversation_id,serde_json::to_value(&binding.file_ref)),
        _=>return Ok(()),
    };
    let media=binding.blob_ref();
    let row=tx.query_opt("SELECT s.media_ref_json FROM yichen_server.conversation_message_media p
        JOIN yichen_server.conversation_media_snapshots s ON s.workspace_id=p.workspace_id AND s.media_id=p.media_id
        JOIN yichen_server.conversation_messages m ON m.workspace_id=p.workspace_id AND m.message_id=p.message_id
        WHERE p.workspace_id=$1 AND p.message_id=$2 AND p.media_id=$3 AND m.thread_id=$4",
        &[&scope_id,message,&media.id(),conversation]).map_err(|_|ServerConversationError::database())?
        .ok_or_else(personal_denied)?;
    let saved: serde_json::Value = serde_json::from_str(&row.get::<_, String>(0))
        .map_err(|_| ServerConversationError::corrupt())?;
    if saved != expected.map_err(|_|ServerConversationError::invalid())? {
        return Err(personal_denied());
    }
    Ok(())
}

fn verify_snapshot_row(
    client: &mut impl GenericClient,
    authority: &NativeConversationMediaAuthorization,
) -> Result<(), ServerConversationError> {
    let media = authority.binding.blob_ref();
    let row = client
        .query_opt(
            "SELECT media_ref_json
        FROM yichen_server.conversation_media_snapshots WHERE workspace_id=$1 AND media_id=$2",
            &[&authority.scope_id, &media.id()],
        )
        .map_err(|_| ServerConversationError::database())?
        .ok_or_else(personal_denied)?;
    let saved_media: serde_json::Value = serde_json::from_str(&row.get::<_, String>(0))
        .map_err(|_| ServerConversationError::corrupt())?;
    let expected=match media {
        yichen_contracts::ConversationTransferBlobRef::Image(media)=>serde_json::to_value(media),
        yichen_contracts::ConversationTransferBlobRef::File(file)=>serde_json::to_value(file),
    }.map_err(|_|ServerConversationError::invalid())?;
    if saved_media != expected {
        return Err(personal_conflict());
    }
    let upload=match &authority.binding {
        ConversationMediaTransferBindingV1::Upload {binding}=>Some((&binding.publication,&binding.conversation_id,serde_json::to_value(binding))),
        ConversationMediaTransferBindingV1::FileUpload {binding}=>Some((&binding.publication,&binding.conversation_id,serde_json::to_value(binding))),
        _=>None,
    };
    if let Some((publication,conversation,expected))=upload {
        let publication_sha = media_publication_sha256(publication)?;
        let row=client.query_opt("SELECT upload_binding_json FROM yichen_server.conversation_media_uploads
            WHERE workspace_id=$1 AND media_id=$2 AND thread_id=$3 AND uploader_actor_id=$4 AND publication_sha256=$5",
            &[&authority.scope_id,&media.id(),conversation,&authority.actor_id,&publication_sha])
            .map_err(|_|ServerConversationError::database())?.ok_or_else(personal_denied)?;
        let saved: serde_json::Value =
            serde_json::from_str(&row.get::<_, String>(0))
                .map_err(|_| ServerConversationError::corrupt())?;
        if saved != expected.map_err(|_|ServerConversationError::invalid())? {
            return Err(personal_conflict());
        }
    }
    Ok(())
}

pub(in crate::conversation) fn media_publication_sha256(
    publication: &ConversationMediaPublicationV1,
) -> Result<String, ServerConversationError> {
    yichen_contracts::pdi_relay_canonical_sha256(&(
        "yichen.conversation.media.publication.v1",
        publication,
    ))
    .map_err(|_| ServerConversationError::invalid())
}
