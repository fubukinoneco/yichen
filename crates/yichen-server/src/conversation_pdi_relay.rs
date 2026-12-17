use super::*;
use yichen_contracts::{
    PdiDeliveryRefV1, PdiIssuedEventSourceV3, PdiNativePrincipalBindingV1, PdiOriginV1,
    PdiRelayAckV3, PdiRelayAcknowledgedV3, PdiRelayActorKind, PdiRelayAiPublishV3,
    PdiRelayAiReceiptV3, PdiRelayCursorV1, PdiRelayEventActorV3, PdiRelayEventConversationV3,
    PdiRelayEventV3, PdiRelayEventsV3, PdiRelayPullV3, PdiRelayScopeV1, PdiSoftwareSourceRefV1,
    pdi_relay_canonical_sha256,
};

/// Native capture of the current primary Server, never a deserializable selector.
/// The caller verifies the original license/runtime binding before capture and
/// supplies the original native admission fence for every store operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdiConversationServerBinding {
    server_id: String,
    workspace_id: String,
    creator_member_id: String,
    owner: crate::ServerOwnerRecord,
    host: PersonalConversationHostBinding,
}

/// Original native creator evidence, only used by the local native send owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdiConversationNativeAuthor {
    binding: PdiConversationServerBinding,
    principal: PersonalConversationPrincipal,
}

impl PdiConversationNativeAuthor {
    pub fn from_native_authority(
        binding: PdiConversationServerBinding,
        principal: &PersonalConversationPrincipal,
    ) -> Result<Self, ServerConversationError> {
        if binding.host != principal.host
            || principal.person_id != principal.host.person_id
            || principal.device_id != principal.host.device_id
            || principal.source_workspace_id != principal.host.source_workspace_id
            || principal.native_principal_id != native_binding(&principal.host).native_principal_id
        {
            return Err(personal_denied());
        }
        Ok(Self {
            binding,
            principal: principal.clone(),
        })
    }

    pub(crate) fn validate_current(
        &self,
        tx: &mut Transaction<'_>,
        session: &ServerConversationSessionRequest,
        now: u64,
    ) -> Result<String, ServerConversationError> {
        if session.workspace_id != self.binding.workspace_id
            || session.member_id != self.binding.creator_member_id
        {
            return Err(personal_denied());
        }
        pdi_context(
            tx,
            &self.principal,
            &self.binding.scope(),
            Some(&self.binding),
            now,
        )?
        .ok_or_else(personal_denied)?;
        if tx
            .query_opt(
                "SELECT 1 FROM yichen_server.short_sessions WHERE workspace_id=$1 AND session_id=$2
            AND member_id=$3 AND person_id=$4 AND device_id=$5 AND state='active'",
                &[
                    &session.workspace_id,
                    &session.session_id,
                    &session.member_id,
                    &self.principal.person_id,
                    &self.principal.device_id,
                ],
            )
            .map_err(|_| ServerConversationError::database())?
            .is_none()
        {
            return Err(personal_denied());
        }
        serde_json::to_string(&self.binding.native_origin())
            .map_err(|_| ServerConversationError::corrupt())
    }

    pub(crate) fn principal(&self) -> &PersonalConversationPrincipal {
        &self.principal
    }
}

impl PdiConversationServerBinding {
    pub fn from_verified_runtime(
        verified: &crate::VerifiedServerRuntimeBinding,
        creator: &crate::ServerMemberRecord,
        host: PersonalConversationHostBinding,
    ) -> Result<Self, ServerConversationError> {
        let owner = &verified.owner;
        if verified.workspace.state != crate::ServerWorkspaceState::Active
            || owner.workspace_id != verified.workspace.workspace_id
            || owner.person_id != host.person_id
            || owner.device_id != host.device_id
            || creator.workspace_id != owner.workspace_id
            || creator.server_id != verified.workspace.server_id
            || creator.person_id != owner.person_id
            || creator.role != yichen_contracts::ServerMemberRole::Owner
            || creator.primary_role_id != "core_administrator"
            || creator.status != yichen_contracts::ServerMemberStatus::Active
        {
            return Err(personal_denied());
        }
        Ok(Self {
            server_id: verified.workspace.server_id.clone(),
            workspace_id: owner.workspace_id.clone(),
            creator_member_id: creator.member_id.clone(),
            owner: owner.clone(),
            host,
        })
    }

    pub fn scope(&self) -> PdiRelayScopeV1 {
        PdiRelayScopeV1::Server {
            server_id: self.server_id.clone(),
            workspace_id: self.workspace_id.clone(),
        }
    }

    pub fn native_origin(&self) -> PdiOriginV1 {
        PdiOriginV1::Server {
            version: 1,
            server_id: self.server_id.clone(),
            workspace_id: self.workspace_id.clone(),
            actor_ref: self.creator_member_id.clone(),
            verified_native_owner: Some(native_binding(&self.host)),
            source_ref: None,
        }
    }
}

struct PdiContext {
    scope_id: String,
    scope: PdiRelayScopeV1,
    directory_revision: String,
    exposed: bool,
}

fn is_host_source(principal: &PersonalConversationPrincipal) -> bool {
    principal.person_id == principal.host.person_id
        && principal.device_id == principal.host.device_id
        && principal.source_workspace_id == principal.host.source_workspace_id
}

fn excludes_local_server_source(
    context: &PdiContext,
    principal: &PersonalConversationPrincipal,
) -> bool {
    matches!(context.scope, PdiRelayScopeV1::Server { .. }) && is_host_source(principal)
}

fn native_binding(host: &PersonalConversationHostBinding) -> PdiNativePrincipalBindingV1 {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"yichen.native-device-principal.v1\0");
    hash.update(host.person_id.as_bytes());
    hash.update(b"\0");
    hash.update(host.device_id.as_bytes());
    PdiNativePrincipalBindingV1 {
        person_id: host.person_id.clone(),
        device_id: host.device_id.clone(),
        source_workspace_id: host.source_workspace_id.clone(),
        native_principal_id: format!("{:x}", hash.finalize()),
    }
}

fn target_source(principal: &PersonalConversationPrincipal) -> PdiSoftwareSourceRefV1 {
    PdiSoftwareSourceRefV1 {
        person_id: principal.person_id.clone(),
        device_id: principal.device_id.clone(),
        source_workspace_id: principal.source_workspace_id.clone(),
        software_id: "beichen".into(),
    }
}

fn lock_pdi_source(
    tx: &mut Transaction<'_>,
    principal: &PersonalConversationPrincipal,
) -> Result<(), ServerConversationError> {
    let host = &principal.host;
    let key = canonical_fingerprint(&json!([
        "conversation.personal.host.v1",
        host.person_id,
        host.device_id,
        host.source_workspace_id,
        host.database_binding
    ]))?;
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended($1,0))",
        &[&key],
    )
    .map_err(|_| ServerConversationError::database())?;
    Ok(())
}

fn pdi_context(
    tx: &mut Transaction<'_>,
    principal: &PersonalConversationPrincipal,
    scope: &PdiRelayScopeV1,
    server: Option<&PdiConversationServerBinding>,
    now: u64,
) -> Result<Option<PdiContext>, ServerConversationError> {
    scope
        .validate()
        .map_err(|_| ServerConversationError::invalid())?;
    let row = match scope {
        PdiRelayScopeV1::Personal { workspace_id } => {
            if workspace_id != &principal.host.source_workspace_id {
                return Err(personal_denied());
            }
            tx.query_opt(
                "SELECT workspace_id,directory_revision,true FROM yichen_server.conversation_scopes
                WHERE scope_kind='personal' AND host_person_id=$1 AND host_device_id=$2
                  AND host_source_workspace_id=$3 AND host_database_binding=$4 FOR SHARE",
                &[
                    &principal.host.person_id,
                    &principal.host.device_id,
                    &principal.host.source_workspace_id,
                    &principal.host.database_binding,
                ],
            )
            .map_err(|_| ServerConversationError::database())?
        }
        PdiRelayScopeV1::Server { .. } => {
            let binding = server
                .filter(|binding| binding.scope() == *scope && binding.host == principal.host)
                .ok_or_else(personal_denied)?;
            Some(tx.query_opt("SELECT s.workspace_id,s.directory_revision,c.pdi_server_exposed
                FROM yichen_server.conversation_scopes s
                JOIN yichen_server.workspaces w ON w.workspace_id=s.workspace_id
                JOIN yichen_server.owners o ON o.workspace_id=w.workspace_id
                JOIN yichen_server.members m ON m.workspace_id=o.workspace_id AND m.member_id=$3
                JOIN yichen_server.conversation_settings c ON c.workspace_id=s.workspace_id
                WHERE s.scope_kind='server' AND w.workspace_id=$1 AND w.server_id=$2 AND w.state='active'
                  AND (w.license_expires_at_unix_ms IS NULL OR w.license_expires_at_unix_ms>$10) AND o.person_id=$4 AND o.device_id=$5
                  AND o.identity_public_key=$6 AND o.device_public_key=$7
                  AND m.person_id=$4 AND m.status='active' AND m.role='owner' AND m.primary_role_id=$8
                  AND o.bound_at_unix_ms=$9 FOR SHARE OF w,o,m,c,s",
                &[&binding.workspace_id,&binding.server_id,&binding.creator_member_id,&binding.owner.person_id,
                  &binding.owner.device_id,&binding.owner.identity_public_key,&binding.owner.device_public_key,
                  &"core_administrator",&to_i64(binding.owner.bound_at_unix_ms)?,&to_i64(now)?])
                .map_err(|_| ServerConversationError::database())?.ok_or_else(personal_denied)?)
        }
    };
    Ok(row.map(|row| PdiContext {
        scope_id: row.get(0),
        scope: scope.clone(),
        directory_revision: row.get::<_, i64>(1).to_string(),
        exposed: row.get(2),
    }))
}

impl PostgresConversationStore {
    pub fn pdi_v3_server_exposure<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        binding: &PdiConversationServerBinding,
        now: u64,
    ) -> Result<bool, ServerConversationError> {
        if principal.person_id != principal.host.person_id
            || principal.device_id != principal.host.device_id
            || principal.source_workspace_id != principal.host.source_workspace_id
        {
            return Err(personal_denied());
        }
        self.pdi_transaction(
            principal,
            admission,
            &binding.scope(),
            Some(binding),
            now,
            |_, context| {
                context
                    .map(|context| context.exposed)
                    .ok_or_else(personal_denied)
            },
        )
    }

    pub fn pdi_v3_ai_publish<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        request: &PdiRelayAiPublishV3,
        server: Option<&PdiConversationServerBinding>,
        now: u64,
    ) -> Result<PdiRelayAiReceiptV3, ServerConversationError> {
        self.pdi_v3_ai_publish_inner(principal,admission,request,server,now,false)
    }

    pub fn pdi_v3_ai_publish_content<A:PersonalConversationAdmission>(&self,principal:&PersonalConversationPrincipal,admission:&A,
        request:&PdiRelayAiPublishV3,server:Option<&PdiConversationServerBinding>,now:u64)->Result<PdiRelayAiReceiptV3,ServerConversationError> {
        self.pdi_v3_ai_publish_inner(principal,admission,request,server,now,true)
    }

    fn pdi_v3_ai_publish_inner<A:PersonalConversationAdmission>(&self,principal:&PersonalConversationPrincipal,admission:&A,
        request:&PdiRelayAiPublishV3,server:Option<&PdiConversationServerBinding>,now:u64,media_content:bool)
        ->Result<PdiRelayAiReceiptV3,ServerConversationError> {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        let fingerprint =
            pdi_relay_canonical_sha256(request).map_err(|_| ServerConversationError::invalid())?;
        let mut live=Vec::new();
        let result=self.pdi_transaction(principal, admission, &request.delivery.scope, server, now, |tx, context| {
            let context = context.ok_or_else(personal_denied)?;
            let (issued, acknowledged) = require_issued(tx, context, principal, &request.delivery)?;
            if !acknowledged || issued.event.conversation.id != request.conversation_id || issued.event.event_id != request.event_id {
                return Err(personal_denied());
            }
            let actor = &request.delivery.recipient_actor_ref;
            lock_personal_mutation(tx, &PersonalContext { scope_id:context.scope_id.clone(),human_actor_id:String::new() },
                "ai", &request.publication_id)?;
            if let Some((saved, receipt)) = pdi_receipt(tx, context, actor, &request.publication_id)? {
                if saved != fingerprint || receipt_delivery(&receipt) != &request.delivery { return Err(personal_conflict()); }
                return Ok(receipt);
            }
            let legacy_shape = PersonalConversationAiPublish { publication_id:request.publication_id.clone(),
                event_id:request.event_id.clone(),conversation_id:request.conversation_id.clone(),
                output:request.output.clone(),output_sha256:request.output_sha256.clone() };
            let (workspace, transport) = match &context.scope {
                PdiRelayScopeV1::Personal {workspace_id} => (workspace_id.as_str(),"personal"),
                PdiRelayScopeV1::Server {workspace_id,..} => (workspace_id.as_str(),"server"),
            };
            let segments=if media_content {
                let output:yichen_contracts::PdiConversationContentOutputV1=serde_json::from_value(request.output.clone()).map_err(|_|ServerConversationError::invalid())?;
                output.validate().map_err(|_|ServerConversationError::invalid())?;
                if serialized_len(&request.output)?>PERSONAL_PAGE_BYTES {return Err(ServerConversationError::invalid());}
                Some(output.content.message_segments().map_err(|_|ServerConversationError::invalid())?)
            } else {None};
            let texts=match &segments {
                Some(segments)=>segments.iter().map(|segment|(segment.legacy_body(),true)).collect(),
                None=>super::relay::validate_public_output_for_scope_with_live(&legacy_shape, workspace, transport,
                    &issued.event.actor.account_id, &issued.event.conversation.kind)?,
            };
            let mut thread = load_thread_for_member(tx,&context.scope_id,&request.conversation_id,actor,true)?;
            if thread.kind == ServerConversationThreadKind::Direct {
                let peer = if thread.direct_member_low_id.as_deref() == Some(actor) {thread.direct_member_high_id.as_deref()}
                    else {thread.direct_member_low_id.as_deref()}.ok_or_else(personal_denied)?;
                if tx.query_opt("SELECT 1 FROM yichen_server.conversation_actors WHERE workspace_id=$1 AND actor_id=$2 AND actor_kind='human'",
                    &[&context.scope_id,&peer]).map_err(|_| ServerConversationError::database())?.is_none() { return Err(personal_denied()); }
            }
            let profile = tx.query_one("SELECT display_name,avatar_data_url FROM yichen_server.conversation_native_profiles
                WHERE workspace_id=$1 AND actor_id=$2 FOR SHARE", &[&context.scope_id,actor]).map_err(|_| ServerConversationError::database())?;
            let mut published = Vec::with_capacity(texts.len());
            let live_key=match &context.scope {
                PdiRelayScopeV1::Personal {..} => personal_live_scope_key(&principal.host,&context.scope_id)?,
                PdiRelayScopeV1::Server {..} => context.scope_id.clone(),
            };
            let live_channel=if transport=="personal" {yichen_contracts::BeichenActivityChannel::PersonalFramework}
                else {yichen_contracts::BeichenActivityChannel::ServerFramework};
            for (index,(text,is_live)) in texts.into_iter().enumerate() {
                let message = insert_conversation_message(&self.crypto,tx,ConversationAuthorSnapshot {
                    scope_id:context.scope_id.clone(),actor_id:actor.clone(),kind:"ai".into(),display_name:profile.get(0),
                    // Existing guest software display metadata, never a role grant.
                    role:matches!(context.scope,PdiRelayScopeV1::Server {..}).then(|| ConversationRoleSnapshot {
                        id:"guest_framework".into(),label:"Guest Beichen".into(),kind:ServerRoleKind::Custom }),
                    native_principal_id:Some(actor.clone()),source_device_id:Some(principal.device_id.clone()),
                    source_workspace_id:Some(principal.source_workspace_id.clone()),avatar_data_url:profile.get(1),
                },&thread,None,text,now)?;
                if let Some(segments)=&segments {
                    content::pin_content(tx,&context.scope_id,actor,&thread.thread_id,&message.message_id,
                        &yichen_contracts::ConversationMediaPublicationV1::AiReply {publication_id:request.publication_id.clone(),delivery:request.delivery.clone()},&segments[index])?;
                }
                if is_live && let Some(body)=message.live_body(workspace,live_channel) {live.push((live_key.clone(),body));}
                published.push(message.message_id);
                thread.latest_thread_sequence=message.thread_sequence;
            }
            publication::record(tx, &self.crypto, &context.scope_id, &thread.thread_id, actor, &published)?;
            let first = published.first().ok_or_else(ServerConversationError::invalid)?;
            let receipt = PdiRelayAiReceiptV3::Published {publication_id:request.publication_id.clone(),receipt_id:random_hex::<16>(&self.crypto)?,
                source_workspace_id:principal.host.source_workspace_id.clone(),source_device_id:principal.host.device_id.clone(),
                event_id:request.event_id.clone(),conversation_id:request.conversation_id.clone(),output_sha256:request.output_sha256.clone(),
                delivery:request.delivery.clone()};
            let receipt_json=serde_json::to_string(&receipt).map_err(|_| ServerConversationError::corrupt())?;
            tx.execute("INSERT INTO yichen_server.conversation_guest_ai_reply_receipts
                (workspace_id,actor_id,publication_id,message_id,request_fingerprint,publication_receipt_json,relay_version)
                VALUES($1,$2,$3,$4,$5,$6,3)", &[&context.scope_id,actor,&request.publication_id,
                    first,&fingerprint,&receipt_json]).map_err(|_| ServerConversationError::database())?;
            Ok(receipt)
        })?;
        for (key,body) in live {crate::live_conversation::publish_committed_body(&key,body);}
        Ok(result)
    }

    pub fn authorize_pdi_media<A:PersonalConversationAdmission>(&self,principal:&PersonalConversationPrincipal,admission:&A,
        binding:&yichen_contracts::ConversationMediaTransferBindingV1,server:Option<&PdiConversationServerBinding>,now:u64)
        ->Result<NativeConversationMediaAuthorization,ServerConversationError> {
        use yichen_contracts::{ConversationMediaTransferBindingV1,ConversationMediaPublicationV1};
        binding.validate().map_err(|_|ServerConversationError::invalid())?;
        self.pdi_transaction(principal,admission,binding.scope(),server,now,|tx,context| {
            let context=context.ok_or_else(personal_denied)?;
            let actor=match binding {
                ConversationMediaTransferBindingV1::Upload {binding}=>{
                    let ConversationMediaPublicationV1::AiReply {delivery,..}=&binding.publication else {return Err(personal_denied());};
                    let (issued,acknowledged)=require_issued(tx,context,principal,delivery)?;
                    if !acknowledged || issued.event.conversation.id!=binding.conversation_id {return Err(personal_denied());}
                    delivery.recipient_actor_ref.clone()
                }
                ConversationMediaTransferBindingV1::Download {..}=>{
                    pdi_media_download_actor(tx,context,principal)?
                }
                ConversationMediaTransferBindingV1::FrameworkDownload {..}
                |ConversationMediaTransferBindingV1::FileUpload {..}
                |ConversationMediaTransferBindingV1::FileDownload {..}=>return Err(personal_denied()),
            };
            load_thread_for_member(tx,&context.scope_id,binding.conversation_id(),&actor,matches!(binding,ConversationMediaTransferBindingV1::Upload {..}))?;
            media::require_download_pin(tx,&context.scope_id,binding)?;
            Ok(NativeConversationMediaAuthorization::from_current(context.scope_id.clone(),actor,binding.clone()))
        })
    }

    pub fn pdi_v3_ai_receipt<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        publication_id: &str,
        delivery: &PdiDeliveryRefV1,
        server: Option<&PdiConversationServerBinding>,
        now: u64,
    ) -> Result<PdiRelayAiReceiptV3, ServerConversationError> {
        if !identifier(publication_id, 256) {
            return Err(ServerConversationError::invalid());
        }
        self.pdi_transaction(
            principal,
            admission,
            &delivery.scope,
            server,
            now,
            |tx, context| {
                let context = context.ok_or_else(personal_denied)?;
                require_issued(tx, context, principal, delivery)?;
                match pdi_receipt(tx, context, &delivery.recipient_actor_ref, publication_id)? {
                    Some((_, receipt)) if receipt_delivery(&receipt) == delivery => Ok(receipt),
                    Some(_) => Err(personal_denied()),
                    None => Ok(PdiRelayAiReceiptV3::NotFound {
                        publication_id: publication_id.into(),
                        delivery: delivery.clone(),
                    }),
                }
            },
        )
    }

    fn pdi_transaction<A: PersonalConversationAdmission, R>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        scope: &PdiRelayScopeV1,
        server: Option<&PdiConversationServerBinding>,
        now: u64,
        action: impl FnOnce(
            &mut Transaction<'_>,
            Option<&PdiContext>,
        ) -> Result<R, ServerConversationError>,
    ) -> Result<R, ServerConversationError> {
        if now == 0 {
            return Err(ServerConversationError::invalid());
        }
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        tx.batch_execute("SET LOCAL transaction_timeout='5s'; SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s'")
            .map_err(|_| ServerConversationError::database())?;
        lock_pdi_source(&mut tx, principal)?;
        let context = pdi_context(&mut tx, principal, scope, server, now)?;
        let result = action(&mut tx, context.as_ref())?;
        let _guard = admission.enter(principal)?;
        tx.commit().map_err(|_| {
            ServerConversationError::new(ServerConversationErrorKind::OutcomeUnknown)
        })?;
        Ok(result)
    }

    /// Read-only discovery; absence never creates a scope, actor or watermark.
    pub fn pdi_v3_scope_eligible<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        scope: &PdiRelayScopeV1,
        server: Option<&PdiConversationServerBinding>,
        now: u64,
    ) -> Result<bool, ServerConversationError> {
        self.pdi_transaction(principal, admission, scope, server, now, |tx, context| {
            let Some(context) = context else {
                return Ok(false);
            };
            Ok(context.exposed
                && !excludes_local_server_source(context, principal)
                && pdi_target(tx, context, principal)?.is_some_and(|(_, accepting, _)| accepting))
        })
    }

    pub fn pdi_v3_source_profile<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        now: u64,
    ) -> Result<PersonalConversationProfilePublish, ServerConversationError> {
        let scope = PdiRelayScopeV1::Personal {
            workspace_id: principal.host.source_workspace_id.clone(),
        };
        self.pdi_transaction(principal, admission, &scope, None, now, |tx, context| {
            let context = context.ok_or_else(personal_denied)?;
            let (actor, _, _) = pdi_target(tx, context, principal)?.ok_or_else(personal_denied)?;
            let row = tx.query_one("SELECT profile_revision,display_name,avatar_data_url FROM yichen_server.conversation_native_profiles
                WHERE workspace_id=$1 AND actor_id=$2", &[&context.scope_id,&actor]).map_err(|_| ServerConversationError::database())?;
            Ok(PersonalConversationProfilePublish { revision: row.get(0), display_name: row.get(1), avatar_data_url: row.get(2) })
        })
    }

    /// Explicit original receive intent, not called by discovery.
    pub fn pdi_v3_set_accepting<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        scope: &PdiRelayScopeV1,
        server: Option<&PdiConversationServerBinding>,
        profile: Option<&PersonalConversationProfilePublish>,
        accepting: bool,
        now: u64,
    ) -> Result<PersonalConversationAccepting, ServerConversationError> {
        self.pdi_transaction(principal, admission, scope, server, now, |tx, context| {
            let context = context.ok_or_else(personal_denied)?;
            if accepting && excludes_local_server_source(context, principal) { return Err(personal_denied()); }
            if accepting && !context.exposed { return Ok(PersonalConversationAccepting { accepting: false }); }
            let existing = pdi_target(tx, context, principal)?;
            let actor = match existing {
                Some((actor, _, _)) => actor,
                None if !accepting => return Ok(PersonalConversationAccepting { accepting: false }),
                None => {
                    let profile = profile.ok_or_else(personal_denied)?;
                    if profile.display_name.trim().is_empty() || profile.display_name.chars().count() > 128
                        || !identifier(&profile.revision, 256) { return Err(ServerConversationError::invalid()); }
                    validate_avatar(profile.avatar_data_url.as_deref())?;
                    let personal = PersonalContext { scope_id: context.scope_id.clone(), human_actor_id: String::new() };
                    let actor = ensure_personal_ai(&self.crypto, tx, &personal, principal)?;
                    let fingerprint = canonical_fingerprint(&serde_json::to_value(profile).map_err(|_| ServerConversationError::invalid())?)?;
                    tx.execute("INSERT INTO yichen_server.conversation_native_profiles
                        (workspace_id,actor_id,profile_revision,profile_fingerprint,display_name,avatar_data_url,updated_at_unix_ms)
                        VALUES($1,$2,$3,$4,$5,$6,$7)", &[&context.scope_id,&actor,&profile.revision,&fingerprint,
                            &profile.display_name,&profile.avatar_data_url,&to_i64(now)?]).map_err(|_| ServerConversationError::database())?;
                    actor
                }
            };
            let mut profile_changed = false;
            if let Some(profile) = profile {
                if !display_name(&profile.display_name) || !identifier(&profile.revision,256) { return Err(ServerConversationError::invalid()); }
                validate_avatar(profile.avatar_data_url.as_deref())?;
                let fingerprint=canonical_fingerprint(&serde_json::to_value(profile).map_err(|_|ServerConversationError::invalid())?)?;
                if let Some(saved)=tx.query_opt("SELECT profile_fingerprint FROM yichen_server.conversation_native_profile_revisions
                    WHERE workspace_id=$1 AND actor_id=$2 AND profile_revision=$3",&[&context.scope_id,&actor,&profile.revision])
                    .map_err(|_|ServerConversationError::database())? && saved.get::<_,String>(0)!=fingerprint {return Err(personal_conflict());}
                tx.execute("INSERT INTO yichen_server.conversation_native_profile_revisions(workspace_id,actor_id,profile_revision,profile_fingerprint)
                    VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",&[&context.scope_id,&actor,&profile.revision,&fingerprint])
                    .map_err(|_|ServerConversationError::database())?;
                profile_changed=tx.execute("UPDATE yichen_server.conversation_native_profiles SET profile_revision=$3,profile_fingerprint=$4,
                    display_name=$5,avatar_data_url=$6,updated_at_unix_ms=$7 WHERE workspace_id=$1 AND actor_id=$2
                    AND (profile_revision<>$3 OR profile_fingerprint<>$4)",&[&context.scope_id,&actor,&profile.revision,&fingerprint,
                        &profile.display_name,&profile.avatar_data_url,&to_i64(now)?]).map_err(|_|ServerConversationError::database())?!=0;
            }
            let sequence = lock_workspace_event_sequence(tx, &context.scope_id)?;
            let changed=tx.execute("UPDATE yichen_server.conversation_native_profiles SET accepting=$3,
                inbound_workspace_event_sequence=CASE WHEN NOT accepting AND $3 THEN $4 ELSE inbound_workspace_event_sequence END
                WHERE workspace_id=$1 AND actor_id=$2 AND accepting<>$3",
                &[&context.scope_id,&actor,&accepting,&to_i64(sequence)?]).map_err(|_| ServerConversationError::database())?;
            if changed!=0 || profile_changed {tx.execute("UPDATE yichen_server.conversation_scopes SET directory_revision=directory_revision+1
                WHERE workspace_id=$1",&[&context.scope_id]).map_err(|_|ServerConversationError::database())?;}
            Ok(PersonalConversationAccepting { accepting })
        })
    }

    /// Local native management only; remote PDI has no operation for this bit.
    pub fn pdi_v3_set_server_exposure<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        binding: &PdiConversationServerBinding,
        exposed: bool,
        now: u64,
    ) -> Result<(), ServerConversationError> {
        if principal.person_id != principal.host.person_id
            || principal.device_id != principal.host.device_id
            || principal.source_workspace_id != principal.host.source_workspace_id
        {
            return Err(personal_denied());
        }
        self.pdi_transaction(principal, admission, &binding.scope(), Some(binding), now, |tx, context| {
            let context = context.ok_or_else(personal_denied)?;
            tx.execute("UPDATE yichen_server.conversation_settings SET pdi_server_exposed=$2 WHERE workspace_id=$1",
                &[&context.scope_id,&exposed]).map_err(|_| ServerConversationError::database())?;
            if !exposed {
                tx.execute("UPDATE yichen_server.conversation_native_profiles SET accepting=false WHERE workspace_id=$1",
                    &[&context.scope_id]).map_err(|_| ServerConversationError::database())?;
            }
            Ok(())
        })
    }

    pub fn pdi_v3_pull<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        request: &PdiRelayPullV3,
        server: Option<&PdiConversationServerBinding>,
        now: u64,
    ) -> Result<PdiRelayEventsV3, ServerConversationError> {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        self.pdi_transaction(principal, admission, &request.scope, server, now, |tx, context| {
            let context = context.ok_or_else(personal_denied)?;
            let mut page = PdiRelayEventsV3 { events: Vec::new(), next_cursor: None };
            if excludes_local_server_source(context, principal) { return Ok(page); }
            let (actor, accepting, lower) = pdi_target(tx, context, principal)?.ok_or_else(personal_denied)?;
            if !context.exposed || !accepting { return Ok(page); }
            require_legacy_settled(tx, context, &actor, false)?;
            let rows = tx.query("SELECT m.message_id,m.thread_id,m.body_text,m.created_at_unix_ms,m.author_kind,
                m.author_member_id,m.author_display_name,m.author_native_principal_id,m.author_source_device_id,
                m.author_source_workspace_id,t.thread_kind,a.native_person_id,a.native_device_id,a.native_source_workspace_id,
                a.native_principal_id,m.pdi_author_origin_json,m.workspace_event_sequence,
                g.registered_person_id,g.registered_device_id,g.source_workspace_id,f.actor_id
                FROM yichen_server.conversation_messages m
                JOIN yichen_server.conversation_threads t ON t.workspace_id=m.workspace_id AND t.thread_id=m.thread_id
                JOIN yichen_server.conversation_actors a ON a.workspace_id=m.workspace_id AND a.actor_id=m.author_member_id
                LEFT JOIN yichen_server.conversation_guest_ai g ON g.workspace_id=a.workspace_id AND g.actor_id=a.actor_id
                LEFT JOIN yichen_server.framework_connector f ON f.workspace_id=a.workspace_id AND f.actor_id=a.actor_id
                LEFT JOIN yichen_server.conversation_guest_ai_deliveries d
                  ON d.workspace_id=m.workspace_id AND d.actor_id=$2 AND d.message_id=m.message_id
                WHERE m.workspace_id=$1 AND m.author_member_id<>$2 AND (m.workspace_event_sequence>$3 OR d.message_id IS NOT NULL)
                  AND d.acknowledged_at_unix_ms IS NULL AND (d.relay_version IS NULL OR d.relay_version=3)
                  AND (t.thread_kind='public_room'
                    OR (t.thread_kind='direct' AND (t.direct_member_low_id=$2 OR t.direct_member_high_id=$2)
                        AND EXISTS(SELECT 1 FROM yichen_server.conversation_actors peer WHERE peer.workspace_id=t.workspace_id
                            AND peer.actor_kind='human' AND peer.actor_id=CASE WHEN t.direct_member_low_id=$2
                                THEN t.direct_member_high_id ELSE t.direct_member_low_id END))
                    OR (t.thread_kind='group' AND EXISTS(SELECT 1 FROM yichen_server.conversation_groups cg
                        JOIN yichen_server.conversation_group_members gm ON gm.workspace_id=cg.workspace_id AND gm.thread_id=cg.thread_id
                        WHERE cg.workspace_id=t.workspace_id AND cg.thread_id=t.thread_id AND cg.dissolved_at_unix_ms IS NULL AND gm.actor_id=$2)))
                ORDER BY m.workspace_event_sequence LIMIT $4",
                &[&context.scope_id,&actor,&lower,&(i64::from(request.limit)+1)]).map_err(|_| ServerConversationError::database())?;
            let has_more = rows.len() > usize::from(request.limit);
            let mut last_sequence = None;
            for row in rows.iter().take(usize::from(request.limit)) {
                let event_id: String = row.get(0);
                let saved = load_issued(tx, context, &actor, &event_id)?;
                let issued = match saved {
                    Some((issued, _)) => issued,
                    None => {
                        let event = pdi_event_from_row(row, context, principal, server)?;
                        let delivery = PdiDeliveryRefV1 { scope: context.scope.clone(), recipient_actor_ref: actor.clone(),
                            target_source_ref: target_source(principal), event_id: event.event_id.clone(),
                            event_sha256: pdi_relay_canonical_sha256(&event).map_err(|_| ServerConversationError::corrupt())?,
                            origin_sha256: pdi_relay_canonical_sha256(&event.origin).map_err(|_| ServerConversationError::corrupt())? };
                        PdiIssuedEventSourceV3 { event, delivery, directory_revision: context.directory_revision.clone() }
                    }
                };
                issued.validate().map_err(|_| ServerConversationError::corrupt())?;
                if issued.delivery.target_source_ref != target_source(principal) { return Err(ServerConversationError::corrupt()); }
                page.events.push(issued.clone());
                if serialized_len(&page)? > PERSONAL_PAGE_BYTES {
                    page.events.pop(); page.next_cursor = last_sequence.map(|sequence: i64| PdiRelayCursorV1 {
                        version:1, scope:context.scope.clone(), after_sequence:sequence.to_string() }); break;
                }
                let sequence: i64 = row.get(16);
                let snapshot = serde_json::to_string(&issued).map_err(|_| ServerConversationError::corrupt())?;
                tx.execute("INSERT INTO yichen_server.conversation_guest_ai_deliveries
                    (workspace_id,actor_id,message_id,thread_id,workspace_event_sequence,event_id,relay_version,issued_snapshot_json)
                    VALUES($1,$2,$3,$4,$5,$6,3,$7) ON CONFLICT DO NOTHING",
                    &[&context.scope_id,&actor,&event_id,&issued.event.conversation.id,&sequence,&event_id,&snapshot])
                    .map_err(|_| ServerConversationError::database())?;
                last_sequence = Some(sequence);
            }
            if has_more && page.next_cursor.is_none() {
                page.next_cursor = last_sequence.map(|sequence| PdiRelayCursorV1 { version:1, scope:context.scope.clone(), after_sequence:sequence.to_string() });
            }
            Ok(page)
        })
    }

    /// Reproof/readback ignores receive/exposure OFF, never current discovery.
    pub fn pdi_v3_event_source<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        delivery: &PdiDeliveryRefV1,
        server: Option<&PdiConversationServerBinding>,
        now: u64,
    ) -> Result<PdiIssuedEventSourceV3, ServerConversationError> {
        self.pdi_transaction(
            principal,
            admission,
            &delivery.scope,
            server,
            now,
            |tx, context| {
                let context = context.ok_or_else(personal_denied)?;
                Ok(require_issued(tx, context, principal, delivery)?.0)
            },
        )
    }

    pub fn pdi_v3_content_event_source<A:PersonalConversationAdmission>(&self,principal:&PersonalConversationPrincipal,admission:&A,
        delivery:&PdiDeliveryRefV1,server:Option<&PdiConversationServerBinding>,now:u64)
        ->Result<yichen_contracts::PdiIssuedContentEventSourceV1,ServerConversationError>{
        self.pdi_transaction(principal,admission,&delivery.scope,server,now,|tx,context|{
            let context=context.ok_or_else(personal_denied)?;
            let source=require_issued(tx,context,principal,delivery)?.0;
            load_thread_for_member(tx,&context.scope_id,&source.event.conversation.id,&delivery.recipient_actor_ref,false)?;
            let content=content::load_content(tx,&context.scope_id,&source.event.event_id,&source.event.text)?;
            let result=yichen_contracts::PdiIssuedContentEventSourceV1 {version:1,source,content};
            result.validate().map_err(|_|ServerConversationError::corrupt())?;
            Ok(result)
        })
    }

    pub fn pdi_v3_ack<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        request: &PdiRelayAckV3,
        server: Option<&PdiConversationServerBinding>,
        now: u64,
    ) -> Result<PdiRelayAcknowledgedV3, ServerConversationError> {
        request
            .validate()
            .map_err(|_| ServerConversationError::invalid())?;
        let scope = &request.deliveries[0].scope;
        if request
            .deliveries
            .iter()
            .any(|delivery| &delivery.scope != scope)
        {
            return Err(ServerConversationError::invalid());
        }
        self.pdi_transaction(principal, admission, scope, server, now, |tx, context| {
            let context = context.ok_or_else(personal_denied)?;
            let mut result = PdiRelayAcknowledgedV3 { acknowledged_deliveries: Vec::new() };
            for delivery in &request.deliveries {
                match require_issued(tx, context, principal, delivery) {
                    Ok(_) => {
                        tx.execute("UPDATE yichen_server.conversation_guest_ai_deliveries SET acknowledged_at_unix_ms=COALESCE(acknowledged_at_unix_ms,$4)
                            WHERE workspace_id=$1 AND actor_id=$2 AND event_id=$3 AND relay_version=3",
                            &[&context.scope_id,&delivery.recipient_actor_ref,&delivery.event_id,&to_i64(now)?])
                            .map_err(|_| ServerConversationError::database())?;
                        result.acknowledged_deliveries.push(delivery.clone());
                    }
                    Err(error) if error.kind() == ServerConversationErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(result)
        })
    }

    /// Holds the original Host advisory key until the callback has replaced the
    /// old session under its native/trust fence. No source-side debt is attested.
    pub fn pdi_v3_with_legacy_settled<A: PersonalConversationAdmission, R, E>(
        &self,
        principal: &PersonalConversationPrincipal,
        _admission: &A,
        scope: &PdiRelayScopeV1,
        server: Option<&PdiConversationServerBinding>,
        now: u64,
        action: impl FnOnce() -> Result<R, E>,
    ) -> Result<Result<R, E>, ServerConversationError> {
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerConversationError::database())?;
        tx.batch_execute("SET LOCAL transaction_timeout='5s'; SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s'")
            .map_err(|_| ServerConversationError::database())?;
        lock_pdi_source(&mut tx, principal)?;
        if let Some(context) = pdi_context(&mut tx, principal, scope, server, now)?
            && let Some((actor, _, _)) = pdi_target(&mut tx, &context, principal)?
        {
            require_legacy_settled(&mut tx, &context, &actor, true)?;
        }
        // The innermost callback enters the original native/trust fence once,
        // after all scope inventories, and replaces the session before unlock.
        let result = action();
        // Drop rolls back this read-only transaction outside all native fences.
        drop(tx);
        Ok(result)
    }
}

fn receipt_delivery(receipt: &PdiRelayAiReceiptV3) -> &PdiDeliveryRefV1 {
    match receipt {
        PdiRelayAiReceiptV3::Published { delivery, .. }
        | PdiRelayAiReceiptV3::NotFound { delivery, .. } => delivery,
    }
}

pub(super) fn personal_media_download_actor(
    tx: &mut Transaction<'_>,
    principal: &PersonalConversationPrincipal,
    scope: &PdiRelayScopeV1,
    now: u64,
) -> Result<String, ServerConversationError> {
    let context = pdi_context(tx, principal, scope, None, now)?.ok_or_else(personal_denied)?;
    pdi_media_download_actor(tx, &context, principal)
}

fn pdi_media_download_actor(
    tx: &mut Transaction<'_>,
    context: &PdiContext,
    principal: &PersonalConversationPrincipal,
) -> Result<String, ServerConversationError> {
    if !context.exposed {
        return Err(personal_denied());
    }
    Ok(pdi_target(tx, context, principal)?.ok_or_else(personal_denied)?.0)
}

fn pdi_receipt(
    tx: &mut Transaction<'_>,
    context: &PdiContext,
    actor: &str,
    publication: &str,
) -> Result<Option<(String, PdiRelayAiReceiptV3)>, ServerConversationError> {
    tx.query_opt("SELECT request_fingerprint,publication_receipt_json FROM yichen_server.conversation_guest_ai_reply_receipts
        WHERE workspace_id=$1 AND actor_id=$2 AND publication_id=$3 AND relay_version=3",
        &[&context.scope_id,&actor,&publication]).map_err(|_| ServerConversationError::database())?.map(|row| {
            let json:Option<String>=row.get(1);
            let receipt:PdiRelayAiReceiptV3=serde_json::from_str(&json.ok_or_else(ServerConversationError::corrupt)?)
                .map_err(|_| ServerConversationError::corrupt())?;
            match &receipt {
                PdiRelayAiReceiptV3::Published {publication_id,delivery,..} if publication_id==publication
                    && delivery.scope==context.scope && delivery.recipient_actor_ref==actor => {},
                _ => return Err(ServerConversationError::corrupt()),
            }
            Ok((row.get::<_,Option<String>>(0).ok_or_else(ServerConversationError::corrupt)?,receipt))
        }).transpose()
}

fn pdi_target(
    tx: &mut Transaction<'_>,
    context: &PdiContext,
    principal: &PersonalConversationPrincipal,
) -> Result<Option<(String, bool, i64)>, ServerConversationError> {
    tx.query_opt("SELECT a.actor_id,p.accepting,p.inbound_workspace_event_sequence
        FROM yichen_server.conversation_actors a JOIN yichen_server.conversation_native_profiles p
          ON p.workspace_id=a.workspace_id AND p.actor_id=a.actor_id
        WHERE a.workspace_id=$1 AND a.actor_kind='ai' AND a.native_person_id=$2 AND a.native_device_id=$3
          AND a.native_source_workspace_id=$4 AND a.native_principal_id=a.actor_id",
        &[&context.scope_id,&principal.person_id,&principal.device_id,&principal.source_workspace_id])
        .map_err(|_| ServerConversationError::database()).map(|row| row.map(|row| (row.get(0),row.get(1),row.get(2))))
}

fn require_legacy_settled(
    tx: &mut Transaction<'_>,
    context: &PdiContext,
    actor: &str,
    _activation: bool,
) -> Result<(), ServerConversationError> {
    let exists: bool = tx.query_one("SELECT EXISTS(SELECT 1 FROM yichen_server.conversation_guest_ai_deliveries
        WHERE workspace_id=$1 AND actor_id=$2 AND relay_version=2 AND acknowledged_at_unix_ms IS NULL)",
        &[&context.scope_id,&actor]).map_err(|_| ServerConversationError::database())?.get(0);
    if exists {
        return Err(ServerConversationError::new(
            ServerConversationErrorKind::LegacySettlementRequired,
        ));
    }
    Ok(())
}

fn load_issued(
    tx: &mut Transaction<'_>,
    context: &PdiContext,
    actor: &str,
    event: &str,
) -> Result<Option<(PdiIssuedEventSourceV3, bool)>, ServerConversationError> {
    tx.query_opt("SELECT issued_snapshot_json,acknowledged_at_unix_ms IS NOT NULL FROM yichen_server.conversation_guest_ai_deliveries
        WHERE workspace_id=$1 AND actor_id=$2 AND event_id=$3 AND relay_version=3 FOR SHARE",
        &[&context.scope_id,&actor,&event]).map_err(|_| ServerConversationError::database())?
        .map(|row| {
            let saved: Option<String> = row.get(0);
            let issued: PdiIssuedEventSourceV3 = serde_json::from_str(&saved.ok_or_else(ServerConversationError::corrupt)?)
                .map_err(|_| ServerConversationError::corrupt())?;
            issued.validate().map_err(|_| ServerConversationError::corrupt())?;
            if issued.delivery.scope != context.scope || issued.delivery.recipient_actor_ref != actor || issued.event.event_id != event {
                return Err(ServerConversationError::corrupt());
            }
            Ok((issued,row.get(1)))
        }).transpose()
}

fn require_issued(
    tx: &mut Transaction<'_>,
    context: &PdiContext,
    principal: &PersonalConversationPrincipal,
    delivery: &PdiDeliveryRefV1,
) -> Result<(PdiIssuedEventSourceV3, bool), ServerConversationError> {
    delivery
        .validate()
        .map_err(|_| ServerConversationError::invalid())?;
    let (actor, _, _) = pdi_target(tx, context, principal)?.ok_or_else(personal_denied)?;
    if delivery.target_source_ref != target_source(principal)
        || delivery.recipient_actor_ref != actor
    {
        return Err(personal_denied());
    }
    let saved = load_issued(tx, context, &actor, &delivery.event_id)?
        .ok_or_else(|| ServerConversationError::new(ServerConversationErrorKind::NotFound))?;
    if &saved.0.delivery != delivery {
        return Err(personal_denied());
    }
    Ok(saved)
}

fn pdi_event_from_row(
    row: &Row,
    context: &PdiContext,
    principal: &PersonalConversationPrincipal,
    server: Option<&PdiConversationServerBinding>,
) -> Result<PdiRelayEventV3, ServerConversationError> {
    let author: String = row.get(5);
    let kind: String = row.get(4);
    let actor_kind = match kind.as_str() {
        "human" => PdiRelayActorKind::User,
        "ai" => PdiRelayActorKind::Bot,
        _ => return Err(ServerConversationError::corrupt()),
    };
    let person: Option<String> = row.get(11);
    let device: Option<String> = row.get(12);
    let workspace: Option<String> = row.get(13);
    let native_principal: Option<String> = row.get(14);
    let native_source = match (&person, &device, &workspace, &native_principal) {
        (Some(person), Some(device), Some(workspace), Some(native_principal)) => {
            if row.get::<_, Option<String>>(7).as_ref() != Some(native_principal)
                || row.get::<_, Option<String>>(8).as_ref() != Some(device)
                || row.get::<_, Option<String>>(9).as_ref() != Some(workspace)
            {
                return Err(ServerConversationError::corrupt());
            }
            Some((
                person.clone(),
                device.clone(),
                workspace.clone(),
                native_principal.clone(),
            ))
        }
        (None, None, None, None) => None,
        _ => return Err(ServerConversationError::corrupt()),
    };
    let (account, origin) = match &context.scope {
        PdiRelayScopeV1::Personal { workspace_id } => {
            let (person, device, source_workspace, native_principal) =
                native_source.ok_or_else(ServerConversationError::corrupt)?;
            let (native_author, source_ref, account) = if actor_kind == PdiRelayActorKind::User {
                (
                    Some(PdiNativePrincipalBindingV1 {
                        person_id: person.clone(),
                        device_id: device,
                        source_workspace_id: source_workspace,
                        native_principal_id: native_principal,
                    }),
                    None,
                    person,
                )
            } else {
                (
                    None,
                    Some(PdiSoftwareSourceRefV1 {
                        person_id: person,
                        device_id: device,
                        source_workspace_id: source_workspace,
                        software_id: "beichen".into(),
                    }),
                    author.clone(),
                )
            };
            (
                account,
                PdiOriginV1::Personal {
                    version: 1,
                    workspace_id: workspace_id.clone(),
                    actor_ref: author,
                    native_author,
                    source_ref,
                },
            )
        }
        PdiRelayScopeV1::Server {
            server_id,
            workspace_id,
        } => {
            let saved: Option<String> = row.get(15);
            if actor_kind == PdiRelayActorKind::User {
                match saved {
                    Some(saved) => {
                        let origin: PdiOriginV1 = serde_json::from_str(&saved)
                            .map_err(|_| ServerConversationError::corrupt())?;
                        let binding = server.ok_or_else(personal_denied)?;
                        if origin != binding.native_origin() || origin.actor_ref() != author {
                            return Err(personal_denied());
                        }
                        (binding.owner.person_id.clone(), origin)
                    }
                    None => (
                        author.clone(),
                        PdiOriginV1::Server {
                            version: 1,
                            server_id: server_id.clone(),
                            workspace_id: workspace_id.clone(),
                            actor_ref: author,
                            verified_native_owner: None,
                            source_ref: None,
                        },
                    ),
                }
            } else {
                let source = match native_source {
                    Some((person, device, workspace, _)) => PdiSoftwareSourceRefV1 {
                        person_id: person,
                        device_id: device,
                        source_workspace_id: workspace,
                        software_id: "beichen".into(),
                    },
                    None => match (
                        row.get::<_, Option<String>>(17),
                        row.get::<_, Option<String>>(18),
                        row.get::<_, Option<String>>(19),
                    ) {
                        (Some(person), Some(device), Some(workspace)) => PdiSoftwareSourceRefV1 {
                            person_id: person,
                            device_id: device,
                            source_workspace_id: workspace,
                            software_id: "beichen".into(),
                        },
                        (None, None, None)
                            if row.get::<_, Option<String>>(20).as_ref() == Some(&author) =>
                        {
                            PdiSoftwareSourceRefV1 {
                                person_id: principal.host.person_id.clone(),
                                device_id: principal.host.device_id.clone(),
                                source_workspace_id: principal.host.source_workspace_id.clone(),
                                software_id: "beichen".into(),
                            }
                        }
                        _ => return Err(ServerConversationError::corrupt()),
                    },
                };
                (
                    author.clone(),
                    PdiOriginV1::Server {
                        version: 1,
                        server_id: server_id.clone(),
                        workspace_id: workspace_id.clone(),
                        actor_ref: author,
                        verified_native_owner: None,
                        source_ref: Some(source),
                    },
                )
            }
        }
    };
    let thread_kind: String = row.get(10);
    let event = PdiRelayEventV3 {
        event_id: row.get(0),
        actor: PdiRelayEventActorV3 {
            kind: actor_kind,
            account_id: account,
            display_name: row.get(6),
        },
        conversation: PdiRelayEventConversationV3 {
            id: row.get(1),
            kind: if thread_kind == "direct" {
                "direct"
            } else {
                "group"
            }
            .into(),
        },
        text: row.get(2),
        timestamp_ms: from_i64(row.get(3))?,
        origin,
    };
    event
        .validate()
        .map_err(|_| ServerConversationError::corrupt())?;
    Ok(event)
}
