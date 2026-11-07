use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationEventActor {
    pub kind: String,
    pub account_id: String,
    pub display_name: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationEventThread {
    pub id: String,
    pub kind: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationEvent {
    pub event_id: String,
    pub actor: PersonalConversationEventActor,
    pub conversation: PersonalConversationEventThread,
    pub text: String,
    pub timestamp_ms: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalConversationEvents {
    pub events: Vec<PersonalConversationEvent>,
    pub next_cursor: Option<String>,
}

/// Native host evidence for one event already issued to its registered AI.
/// This is deliberately not a wire DTO or a deserializable authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonalConversationNativeEvent {
    event: PersonalConversationEvent,
    person_id: String,
    device_id: String,
    source_workspace_id: String,
}

impl PersonalConversationNativeEvent {
    pub fn event(&self) -> &PersonalConversationEvent {
        &self.event
    }
    pub fn person_id(&self) -> &str {
        &self.person_id
    }
    pub fn device_id(&self) -> &str {
        &self.device_id
    }
    pub fn source_workspace_id(&self) -> &str {
        &self.source_workspace_id
    }
}

/// Data from an authenticated source, not a native governance authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationIssuedEventSource {
    pub event: PersonalConversationEvent,
    pub person_id: String,
    pub device_id: String,
    pub source_workspace_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalConversationAcknowledged {
    pub acknowledged_event_ids: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalConversationAccepting {
    pub accepting: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationAiPublish {
    pub publication_id: String,
    pub event_id: String,
    pub conversation_id: String,
    pub output: Value,
    pub output_sha256: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonalConversationPublicationReceipt {
    pub publication_id: String,
    pub receipt_id: String,
    pub source_workspace_id: String,
    pub source_device_id: String,
    pub event_id: String,
    pub conversation_id: String,
    pub output_sha256: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PersonalConversationAiReceipt {
    Published {
        #[serde(flatten)]
        receipt: PersonalConversationPublicationReceipt,
    },
    NotFound {
        publication_id: String,
    },
}

impl PostgresConversationStore {
    pub fn personal_local_event_source<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        event_id: &str,
        now: u64,
    ) -> Result<PersonalConversationNativeEvent, ServerConversationError> {
        if !identifier(event_id, 256)
            || principal.device_id() != principal.host().device_id()
            || principal.source_workspace_id() != principal.host().source_workspace_id()
        {
            return Err(personal_denied());
        }
        self.personal_transaction(principal, admission, now, |tx, context| {
            issued_personal_event_source(tx,context,principal,event_id)
        })
    }

    pub fn personal_local_content_event_source<A:PersonalConversationAdmission>(&self,principal:&PersonalConversationPrincipal,
        admission:&A,event_id:&str,now:u64)->Result<(PersonalConversationNativeEvent,yichen_contracts::ConversationContentV1,Vec<NativeConversationMediaAuthorization>),ServerConversationError>{
        if !identifier(event_id,256)||principal.device_id()!=principal.host().device_id()
            ||principal.source_workspace_id()!=principal.host().source_workspace_id(){return Err(personal_denied());}
        self.personal_transaction(principal,admission,now,|tx,context|{
            let source=issued_personal_event_source(tx,context,principal,event_id)?;
            let actor=registered_personal_ai(tx,context,principal,false)?;
            load_thread_for_member(tx,&context.scope_id,&source.event.conversation.id,&actor,false)?;
            let content=content::load_content(tx,&context.scope_id,&source.event.event_id,&source.event.text)?;
            let mut media=Vec::new();
            for part in &content.parts {
                if let yichen_contracts::ConversationContentPartV1::Attachment {attachment,..}=part {
                    let binding=yichen_contracts::ConversationMediaTransferBindingV1::Download {binding:yichen_contracts::ConversationMediaDownloadBindingV1 {
                        version:1,scope:yichen_contracts::PdiRelayScopeV1::Personal {workspace_id:principal.host().source_workspace_id().into()},
                        conversation_id:source.event.conversation.id.clone(),message_id:source.event.event_id.clone(),media_ref:attachment.media_ref.clone()}};
                    require_download_pin(tx,&context.scope_id,&binding)?;
                    media.push(NativeConversationMediaAuthorization::from_current(context.scope_id.clone(),actor.clone(),binding));
                }
            }
            Ok((source,content,media))
        })
    }

    pub fn personal_issued_event_source<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        event_id: &str,
        now: u64,
    ) -> Result<PersonalConversationIssuedEventSource, ServerConversationError> {
        if !identifier(event_id,256) {return Err(ServerConversationError::invalid());}
        self.personal_transaction(principal,admission,now,|tx,context| {
            let native=issued_personal_event_source(tx,context,principal,event_id)?;
            Ok(PersonalConversationIssuedEventSource {event:native.event,person_id:native.person_id,
                device_id:native.device_id,source_workspace_id:native.source_workspace_id})
        })
    }

    /// Native receive intent only. Never route a caller-supplied JSON true to
    /// this API. A profile upload alone does not change this default-false bit.
    pub fn personal_set_accepting<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        accepting: bool,
        now: u64,
    ) -> Result<PersonalConversationAccepting, ServerConversationError> {
        self.personal_transaction(principal, admission, now, |tx, context| {
            let actor_id = match registered_personal_ai_if_present(tx, context, principal, false)? {
                Some(actor_id) => actor_id,
                None if !accepting => return Ok(PersonalConversationAccepting { accepting: false }),
                None => return Err(personal_denied()),
            };
            let sequence = lock_workspace_event_sequence(tx,&context.scope_id)?;
            let changed=tx.execute(
                "UPDATE yichen_server.conversation_native_profiles SET accepting=$3,
                    inbound_workspace_event_sequence=CASE WHEN NOT accepting AND $3 THEN $4 ELSE inbound_workspace_event_sequence END
                 WHERE workspace_id=$1 AND actor_id=$2 AND accepting<>$3",
                &[&context.scope_id,&actor_id,&accepting,&to_i64(sequence)?],
            ).map_err(|_| ServerConversationError::database())?;
            if changed!=0 {
                tx.execute("UPDATE yichen_server.conversation_scopes SET directory_revision=directory_revision+1 WHERE workspace_id=$1",
                    &[&context.scope_id]).map_err(|_|ServerConversationError::database())?;
            }
            Ok(PersonalConversationAccepting { accepting })
        })
    }

    pub fn personal_stop_accepting<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        now: u64,
    ) -> Result<PersonalConversationAccepting, ServerConversationError> {
        self.personal_set_accepting(principal, admission, false, now)
    }

    pub fn personal_pull<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        cursor: Option<&str>,
        limit: u16,
        now: u64,
    ) -> Result<PersonalConversationEvents, ServerConversationError> {
        // A cursor is an advisory continuation, never an acknowledgement or a
        // lower bound that can skip an unaccepted event after reconnection.
        validate_page(cursor, limit, false)?;
        self.personal_transaction(principal,admission,now,|tx,context| {
            let actor_id = registered_personal_ai(tx,context,principal,false)?;
            let profile = tx.query_one(
                "SELECT accepting,inbound_workspace_event_sequence FROM yichen_server.conversation_native_profiles
                 WHERE workspace_id=$1 AND actor_id=$2 FOR SHARE", &[&context.scope_id,&actor_id],
            ).map_err(|_| ServerConversationError::database())?;
            if !profile.get::<_,bool>(0) { return Ok(PersonalConversationEvents { events: vec![], next_cursor: None }); }
            let lower: i64 = profile.get(1);
            let rows = tx.query(
                "SELECT m.message_id,m.thread_id,m.body_text,m.created_at_unix_ms,
                    m.author_kind,m.author_native_principal_id,m.author_display_name,
                    t.thread_kind,m.workspace_event_sequence
                 FROM yichen_server.conversation_messages m JOIN yichen_server.conversation_threads t
                   ON t.workspace_id=m.workspace_id AND t.thread_id=m.thread_id
                 LEFT JOIN yichen_server.conversation_guest_ai_deliveries d
                   ON d.workspace_id=m.workspace_id AND d.actor_id=$2 AND d.message_id=m.message_id
                 WHERE m.workspace_id=$1 AND m.author_member_id<>$2
                   AND (m.workspace_event_sequence>$3 OR d.message_id IS NOT NULL)
                   AND d.acknowledged_at_unix_ms IS NULL
                   AND (d.relay_version IS NULL OR d.relay_version=2)
                   AND (t.thread_kind='public_room'
                     OR (t.thread_kind='direct' AND (t.direct_member_low_id=$2 OR t.direct_member_high_id=$2)
                         AND EXISTS (SELECT 1 FROM yichen_server.conversation_actors peer
                             WHERE peer.workspace_id=t.workspace_id AND peer.actor_kind='human'
                               AND peer.actor_id=CASE WHEN t.direct_member_low_id=$2 THEN t.direct_member_high_id ELSE t.direct_member_low_id END))
                     OR (t.thread_kind='group' AND EXISTS (
                         SELECT 1 FROM yichen_server.conversation_groups g JOIN yichen_server.conversation_group_members gm
                           ON gm.workspace_id=g.workspace_id AND gm.thread_id=g.thread_id
                         WHERE g.workspace_id=t.workspace_id AND g.thread_id=t.thread_id
                           AND g.dissolved_at_unix_ms IS NULL AND gm.actor_id=$2)))
                 ORDER BY m.workspace_event_sequence ASC LIMIT $4",
                &[&context.scope_id,&actor_id,&lower,&(i64::from(limit)+1)],
            ).map_err(|_| ServerConversationError::database())?;
            let mut page = PersonalConversationEvents { events: vec![], next_cursor: None };
            let mut last_sequence = None;
            let has_more = rows.len()>usize::from(limit);
            for row in rows.into_iter().take(usize::from(limit)) {
                let event_id: String = row.get(0);
                let thread_id: String = row.get(1);
                let author_kind: String = row.get(4);
                let thread_kind: String = row.get(7);
                let sequence: i64 = row.get(8);
                page.events.push(PersonalConversationEvent { event_id: event_id.clone(),
                    actor: PersonalConversationEventActor { kind: match author_kind.as_str() {
                        "human"=>"user", "ai"=>"bot", _=>return Err(ServerConversationError::corrupt()) }.into(),
                        account_id: row.get::<_,Option<String>>(5).ok_or_else(ServerConversationError::corrupt)?,
                        display_name: row.get(6) },
                    conversation: PersonalConversationEventThread { id: thread_id.clone(),
                        kind: if thread_kind=="direct" {"direct"} else {"group"}.into() },
                    text: row.get(2),timestamp_ms: from_i64(row.get(3))? });
                if serialized_len(&page)?>PERSONAL_PAGE_BYTES {
                    page.events.pop(); page.next_cursor=last_sequence.map(|value:i64|value.to_string()); break;
                }
                tx.execute(
                    "INSERT INTO yichen_server.conversation_guest_ai_deliveries
                     (workspace_id,actor_id,message_id,thread_id,workspace_event_sequence,event_id)
                     VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
                    &[&context.scope_id,&actor_id,&event_id,&thread_id,&sequence,&event_id],
                ).map_err(|_| ServerConversationError::database())?;
                last_sequence=Some(sequence);
            }
            if has_more { page.next_cursor=last_sequence.map(|value|value.to_string()); }
            Ok(page)
        })
    }

    pub fn personal_ack<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        event_ids: &[String],
        now: u64,
    ) -> Result<PersonalConversationAcknowledged, ServerConversationError> {
        if event_ids.is_empty()
            || event_ids.len() > 40
            || event_ids.iter().any(|id| !identifier(id, 256))
        {
            return Err(ServerConversationError::invalid());
        }
        self.personal_transaction(principal, admission, now, |tx, context| {
            let actor_id = registered_personal_ai(tx, context, principal, false)?;
            let mut ids = event_ids.to_vec();
            ids.sort();
            ids.dedup();
            let mut result = PersonalConversationAcknowledged {
                acknowledged_event_ids: vec![],
            };
            for id in ids {
                if tx
                    .execute(
                        "UPDATE yichen_server.conversation_guest_ai_deliveries
                     SET acknowledged_at_unix_ms=COALESCE(acknowledged_at_unix_ms,$4)
                     WHERE workspace_id=$1 AND actor_id=$2 AND event_id=$3 AND relay_version=2",
                        &[&context.scope_id, &actor_id, &id, &to_i64(now)?],
                    )
                    .map_err(|_| ServerConversationError::database())?
                    == 1
                {
                    result.acknowledged_event_ids.push(id);
                }
            }
            Ok(result)
        })
    }

    pub fn personal_ai_publish<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        request: &PersonalConversationAiPublish,
        now: u64,
    ) -> Result<PersonalConversationAiReceipt, ServerConversationError> {
        self.personal_ai_publish_inner(principal, admission, request, now, None)
    }

    /// Only the original native outbox may publish media for its local AI.
    pub fn personal_native_ai_publish_content<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        request: &PersonalConversationAiPublish,
        response_id: &str,
        now: u64,
    ) -> Result<PersonalConversationAiReceipt, ServerConversationError> {
        if principal.device_id() != principal.host().device_id()
            || principal.source_workspace_id() != principal.host().source_workspace_id()
            || !identifier(response_id, 256)
        {
            return Err(personal_denied());
        }
        self.personal_ai_publish_inner(principal, admission, request, now, Some(response_id))
    }

    fn personal_ai_publish_inner<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        request: &PersonalConversationAiPublish,
        now: u64,
        native_response_id: Option<&str>,
    ) -> Result<PersonalConversationAiReceipt, ServerConversationError> {
        if !identifier(&request.publication_id, 256)
            || !identifier(&request.event_id, 256)
            || !lower_hex(&request.conversation_id, 32)
            || !lower_hex(&request.output_sha256, 64)
            || canonical_fingerprint(&request.output)? != request.output_sha256
        {
            return Err(ServerConversationError::invalid());
        }
        let fingerprint = canonical_fingerprint(
            &serde_json::to_value(request).map_err(|_| ServerConversationError::invalid())?,
        )?;
        let mut live=Vec::new();
        let result=self.personal_transaction(principal,admission,now,|tx,context| {
            let actor_id=registered_personal_ai(tx,context,principal,false)?;
            lock_personal_mutation(tx,context,"ai",&request.publication_id)?;
            if let Some((saved,receipt))=personal_publication_receipt(tx,context,&actor_id,&request.publication_id)? {
                if saved!=fingerprint { return Err(personal_conflict()); }
                return Ok(PersonalConversationAiReceipt::Published {receipt});
            }
            // A previously acknowledged exact event, not an accepted-thread
            // watermark, is the only authority to return output.
            let (event_account,public_kind)=confirmed_personal_ai_event(tx,context,&actor_id,
                &request.event_id,&request.conversation_id)?;
            let segments=if native_response_id.is_some() {
                let output:yichen_contracts::PdiConversationContentOutputV1=serde_json::from_value(request.output.clone())
                    .map_err(|_|ServerConversationError::invalid())?;
                output.validate().map_err(|_|ServerConversationError::invalid())?;
                if serialized_len(&request.output)?>PERSONAL_PAGE_BYTES {return Err(ServerConversationError::invalid());}
                Some(output.content.message_segments().map_err(|_|ServerConversationError::invalid())?)
            } else {None};
            let texts=match &segments {
                Some(segments)=>segments.iter().map(|segment|(segment.legacy_body(),true)).collect(),
                None=>validate_public_output_for_scope_with_live(request,&principal.host.source_workspace_id,
                    "personal",&event_account,public_kind)?,
            };
            let thread=personal_ai_reply_thread(tx,context,&actor_id,&request.conversation_id)?;
            let profile=tx.query_one("SELECT display_name,avatar_data_url FROM yichen_server.conversation_native_profiles
                WHERE workspace_id=$1 AND actor_id=$2 FOR SHARE",&[&context.scope_id,&actor_id])
                .map_err(|_|ServerConversationError::database())?;
            let mut first_message=None;
            let mut latest=thread;
            let live_key=personal_live_scope_key(&principal.host,&context.scope_id)?;
            for (index,(body,is_live)) in texts.into_iter().enumerate() {
                let message=insert_conversation_message(&self.crypto,tx,ConversationAuthorSnapshot {
                    scope_id:context.scope_id.clone(),actor_id:actor_id.clone(),kind:"ai".into(),display_name:profile.get(0),role:None,
                    native_principal_id:Some(actor_id.clone()),source_device_id:Some(principal.device_id.clone()),
                    source_workspace_id:Some(principal.source_workspace_id.clone()),avatar_data_url:profile.get(1),
                },&latest,None,body,now)?;
                if let (Some(segments),Some(response_id))=(&segments,native_response_id) {
                    content::pin_content(tx,&context.scope_id,&actor_id,&latest.thread_id,&message.message_id,
                        &yichen_contracts::ConversationMediaPublicationV1::NativeReply {response_id:response_id.into()},
                        &segments[index])?;
                }
                if is_live && let Some(body)=message.live_body(&principal.host.source_workspace_id,
                    yichen_contracts::BeichenActivityChannel::PersonalFramework) {live.push((live_key.clone(),body));}
                if first_message.is_none() {first_message=Some(message.message_id.clone());}
                latest.latest_thread_sequence=message.thread_sequence;
            }
            let first_message=first_message.ok_or_else(ServerConversationError::invalid)?;
            let receipt=PersonalConversationPublicationReceipt {publication_id:request.publication_id.clone(),
                receipt_id:random_hex::<16>(&self.crypto)?,source_workspace_id:principal.host.source_workspace_id.clone(),
                source_device_id:principal.host.device_id.clone(),event_id:request.event_id.clone(),
                conversation_id:request.conversation_id.clone(),output_sha256:request.output_sha256.clone()};
            let receipt_json=serde_json::to_string(&receipt).map_err(|_|ServerConversationError::corrupt())?;
            tx.execute("INSERT INTO yichen_server.conversation_guest_ai_reply_receipts
                (workspace_id,actor_id,publication_id,message_id,request_fingerprint,publication_receipt_json)
                VALUES ($1,$2,$3,$4,$5,$6)",
                &[&context.scope_id,&actor_id,&request.publication_id,&first_message,&fingerprint,&receipt_json])
                .map_err(|_|ServerConversationError::database())?;
            Ok(PersonalConversationAiReceipt::Published {receipt})
        })?;
        for (key,body) in live {crate::live_conversation::publish_committed_body(&key,body);}
        Ok(result)
    }

    pub fn personal_ai_receipt<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        publication_id: &str,
        now: u64,
    ) -> Result<PersonalConversationAiReceipt, ServerConversationError> {
        if !identifier(publication_id, 256) {
            return Err(ServerConversationError::invalid());
        }
        self.personal_transaction(principal, admission, now, |tx, context| {
            let actor_id = registered_personal_ai(tx, context, principal, false)?;
            Ok(
                match personal_publication_receipt(tx, context, &actor_id, publication_id)? {
                    Some((_, receipt)) => PersonalConversationAiReceipt::Published { receipt },
                    None => PersonalConversationAiReceipt::NotFound {
                        publication_id: publication_id.into(),
                    },
                },
            )
        })
    }
}

fn issued_personal_event_source(
    tx:&mut Transaction<'_>,context:&PersonalContext,principal:&PersonalConversationPrincipal,event_id:&str,
)->Result<PersonalConversationNativeEvent,ServerConversationError> {
    let actor_id=registered_personal_ai(tx,context,principal,false)?;
    let row=tx.query_opt(
        "SELECT d.event_id,m.thread_id,m.body_text,m.created_at_unix_ms,
            m.author_kind,m.author_native_principal_id,m.author_display_name,t.thread_kind,
            a.native_person_id,m.author_source_device_id,m.author_source_workspace_id
         FROM yichen_server.conversation_guest_ai_deliveries d
         JOIN yichen_server.conversation_messages m
           ON m.workspace_id=d.workspace_id AND m.message_id=d.message_id AND m.thread_id=d.thread_id
         JOIN yichen_server.conversation_threads t ON t.workspace_id=m.workspace_id AND t.thread_id=m.thread_id
         JOIN yichen_server.conversation_actors a ON a.workspace_id=m.workspace_id AND a.actor_id=m.author_member_id
           AND a.actor_kind=m.author_kind AND a.native_principal_id=m.author_native_principal_id
           AND a.native_device_id=m.author_source_device_id AND a.native_source_workspace_id=m.author_source_workspace_id
         WHERE d.workspace_id=$1 AND d.actor_id=$2 AND d.event_id=$3 AND d.relay_version=2",
        &[&context.scope_id,&actor_id,&event_id],
    ).map_err(|_|ServerConversationError::database())?.ok_or_else(personal_denied)?;
    let person_id:String=row.get::<_,Option<String>>(8).ok_or_else(ServerConversationError::corrupt)?;
    if person_id!=principal.host().person_id() {return Err(personal_denied());}
    let kind:String=row.get(4);
    let thread_kind:String=row.get(7);
    Ok(PersonalConversationNativeEvent {
        event:PersonalConversationEvent {event_id:row.get(0),
            actor:PersonalConversationEventActor {kind:match kind.as_str() {
                "human"=>"user","ai"=>"bot",_=>return Err(ServerConversationError::corrupt())}.into(),
                account_id:row.get::<_,Option<String>>(5).ok_or_else(ServerConversationError::corrupt)?,display_name:row.get(6)},
            conversation:PersonalConversationEventThread {id:row.get(1),kind:if thread_kind=="direct" {"direct"}else{"group"}.into()},
            text:row.get(2),timestamp_ms:from_i64(row.get(3))?},
        person_id,device_id:row.get::<_,Option<String>>(9).ok_or_else(ServerConversationError::corrupt)?,
        source_workspace_id:row.get::<_,Option<String>>(10).ok_or_else(ServerConversationError::corrupt)?,
    })
}

pub(super) fn registered_personal_ai(
    tx: &mut Transaction<'_>,
    context: &PersonalContext,
    principal: &PersonalConversationPrincipal,
    accepting: bool,
) -> Result<String, ServerConversationError> {
    registered_personal_ai_if_present(tx, context, principal, accepting)?
        .ok_or_else(personal_denied)
}

pub(super) fn confirmed_personal_ai_event(
    tx:&mut Transaction<'_>,context:&PersonalContext,actor:&str,event:&str,conversation:&str,
)->Result<(String,&'static str),ServerConversationError> {
    let event=tx.query_opt(
        "SELECT m.author_native_principal_id,t.thread_kind
         FROM yichen_server.conversation_guest_ai_deliveries d JOIN yichen_server.conversation_messages m
           ON m.workspace_id=d.workspace_id AND m.message_id=d.message_id AND m.thread_id=d.thread_id
         JOIN yichen_server.conversation_threads t ON t.workspace_id=d.workspace_id AND t.thread_id=d.thread_id
         WHERE d.workspace_id=$1 AND d.actor_id=$2 AND d.event_id=$3 AND d.thread_id=$4
           AND d.relay_version=2 AND d.acknowledged_at_unix_ms IS NOT NULL FOR SHARE OF d",
        &[&context.scope_id,&actor,&event,&conversation],
    ).map_err(|_|ServerConversationError::database())?.ok_or_else(personal_denied)?;
    let account=event.get::<_,Option<String>>(0).ok_or_else(ServerConversationError::corrupt)?;
    let kind:String=event.get(1);
    Ok((account,if kind=="direct" {"direct"} else {"group"}))
}

pub(super) fn personal_ai_reply_thread(
    tx:&mut Transaction<'_>,context:&PersonalContext,actor:&str,conversation:&str,
)->Result<ThreadRecord,ServerConversationError> {
    let thread=load_thread_for_member(tx,&context.scope_id,conversation,actor,true)?;
    if thread.kind==ServerConversationThreadKind::Direct {
        let peer=if thread.direct_member_low_id.as_deref()==Some(actor) {thread.direct_member_high_id.as_deref()}
            else {thread.direct_member_low_id.as_deref()}.ok_or_else(personal_denied)?;
        if tx.query_opt("SELECT 1 FROM yichen_server.conversation_actors WHERE workspace_id=$1 AND actor_id=$2 AND actor_kind='human'",
            &[&context.scope_id,&peer]).map_err(|_|ServerConversationError::database())?.is_none() {return Err(personal_denied());}
    }
    Ok(thread)
}

fn registered_personal_ai_if_present(
    tx: &mut Transaction<'_>,
    context: &PersonalContext,
    principal: &PersonalConversationPrincipal,
    accepting: bool,
) -> Result<Option<String>, ServerConversationError> {
    tx.query_opt("SELECT a.actor_id FROM yichen_server.conversation_actors a JOIN yichen_server.conversation_native_profiles p
        ON p.workspace_id=a.workspace_id AND p.actor_id=a.actor_id
        WHERE a.workspace_id=$1 AND a.actor_kind='ai' AND a.native_person_id=$2 AND a.native_device_id=$3
          AND a.native_source_workspace_id=$4 AND (NOT $5 OR p.accepting)",
        &[&context.scope_id,&principal.person_id,&principal.device_id,&principal.source_workspace_id,&accepting])
        .map_err(|_|ServerConversationError::database()).map(|row|row.map(|row|row.get(0)))
}

fn personal_publication_receipt(
    tx: &mut Transaction<'_>,
    context: &PersonalContext,
    actor_id: &str,
    publication_id: &str,
) -> Result<Option<(String, PersonalConversationPublicationReceipt)>, ServerConversationError> {
    tx.query_opt("SELECT request_fingerprint,publication_receipt_json FROM yichen_server.conversation_guest_ai_reply_receipts
        WHERE workspace_id=$1 AND actor_id=$2 AND publication_id=$3 AND relay_version=2",
        &[&context.scope_id,&actor_id,&publication_id]).map_err(|_|ServerConversationError::database())?
        .map(|row| {
            let fingerprint:Option<String>=row.get(0);let saved:Option<String>=row.get(1);
            let receipt=serde_json::from_str(&saved.ok_or_else(ServerConversationError::corrupt)?)
                .map_err(|_|ServerConversationError::corrupt())?;
            Ok((fingerprint.ok_or_else(ServerConversationError::corrupt)?,receipt))
        }).transpose()
}

fn validate_public_output(
    request: &PersonalConversationAiPublish,
    host: &PersonalConversationHostBinding,
    event_account: &str,
    kind: &str,
) -> Result<Vec<String>, ServerConversationError> {
    validate_public_output_for_scope(request, &host.source_workspace_id, "personal", event_account, kind)
}

pub(super) fn validate_public_output_for_scope(
    request: &PersonalConversationAiPublish,
    workspace_id: &str,
    transport: &str,
    event_account: &str,
    kind: &str,
) -> Result<Vec<String>, ServerConversationError> {
    Ok(validate_public_output_for_scope_with_live(request,workspace_id,transport,event_account,kind)?
        .into_iter().map(|(text,_)|text).collect())
}

pub(super) fn validate_public_output_for_scope_with_live(
    request:&PersonalConversationAiPublish, workspace_id:&str, transport:&str, event_account:&str, kind:&str,
) -> Result<Vec<(String,bool)>,ServerConversationError> {
    let output = request
        .output
        .as_object()
        .ok_or_else(ServerConversationError::invalid)?;
    exact_fields(
        output,
        &[
            "schema_version",
            "action_id",
            "case_id",
            "connector_id",
            "target",
            "output_type",
            "payload_parts",
            "payload_refs",
            "send_policy",
            "memory_policy",
            "tags",
            "metadata",
        ],
    )?;
    for (field, domain, prefix) in [
        ("case_id", "pdi.external.case.v1", "run_"),
        ("action_id", "pdi.external.action.v1", "sout_"),
    ] {
        let expected = format!(
            "{prefix}{}",
            &canonical_fingerprint(&json!([domain, request.publication_id]))?[..32]
        );
        if output.get(field).and_then(Value::as_str) != Some(expected.as_str()) {
            return Err(personal_denied());
        }
    }
    if output["schema_version"] != "1.0"
        || output["connector_id"] != "yichen.framework.main"
        || !matches!(
            output["output_type"].as_str(),
            Some("send_message" | "show_notification")
        )
        || output["payload_refs"] != json!([])
        || output["send_policy"] != json!({})
        || output["tags"] != json!([])
        || output["memory_policy"] != "write"
        || serialized_len(&request.output)? > PERSONAL_PAGE_BYTES
    {
        return Err(ServerConversationError::invalid());
    }
    let metadata = output["metadata"]
        .as_object()
        .ok_or_else(ServerConversationError::invalid)?;
    exact_fields(metadata, &["response_kind", "sequence"])?;
    if !matches!(
        metadata["response_kind"].as_str(),
        Some("final" | "progress" | "error")
    ) || metadata["sequence"]
        .as_u64()
        .is_none_or(|sequence| sequence > i64::MAX as u64)
    {
        return Err(ServerConversationError::invalid());
    }
    let target = output["target"]
        .as_object()
        .ok_or_else(ServerConversationError::invalid)?;
    exact_fields(
        target,
        &["schema_version", "kind", "target_id", "thread_id", "address", "metadata"],
    )?;
    let session = format!(
        "framework:{}:{kind}:{}",
        workspace_id, request.conversation_id
    );
    if target["schema_version"] != "1.0"
        || target["target_id"] != session
        || target["thread_id"] != Value::Null
        || target["metadata"] != json!({})
        || target["kind"]
            != if kind == "direct" {
                "direct_session"
            } else {
                "group_session"
            }
    {
        return Err(personal_denied());
    }
    let address = target["address"]
        .as_object()
        .ok_or_else(ServerConversationError::invalid)?;
    for key in address.keys() {
        if ![
            "workspace_id",
            "transport",
            "conversation_id",
            "account_id",
            "session_id",
            "scope",
            "actor_id",
            "actor_display_name",
        ]
        .contains(&key.as_str())
        {
            return Err(ServerConversationError::invalid());
        }
    }
    if address.get("workspace_id") != Some(&json!(workspace_id))
        || address.get("transport") != Some(&json!(transport))
        || address.get("conversation_id") != Some(&json!(request.conversation_id))
        || address.get("account_id") != Some(&json!(event_account))
        || address.get("session_id") != Some(&json!(session))
        || address.get("scope") != Some(&json!(kind))
        || address
            .get("actor_id")
            .is_some_and(|value| value != event_account)
        || address
            .get("actor_display_name")
            .is_some_and(|value| !value.as_str().is_some_and(display_name))
    {
        return Err(personal_denied());
    }
    let parts = output["payload_parts"]
        .as_array()
        .ok_or_else(ServerConversationError::invalid)?;
    if parts.is_empty() || parts.len() > 40 {
        return Err(ServerConversationError::invalid());
    }
    let mut texts = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        let part = part
            .as_object()
            .ok_or_else(ServerConversationError::invalid)?;
        exact_fields(
            part,
            &[
                "schema_version",
                "part_id",
                "part_type",
                "content",
                "asset_ref",
                "attachment",
                "mime_type",
                "duration_seconds",
                "size_bytes",
                "alt_text",
                "transcript",
                "metadata",
            ],
        )?;
        let expected = format!(
            "part_{}",
            &canonical_fingerprint(&json!([
                "pdi.external.part.v1",
                request.publication_id,
                index
            ]))?[..32]
        );
        if part["schema_version"] != "1.0"
            || part["part_id"] != expected
            || !matches!(part["part_type"].as_str(), Some("text" | "system_hint"))
            || [
                "asset_ref",
                "attachment",
                "mime_type",
                "duration_seconds",
                "size_bytes",
                "alt_text",
                "transcript",
            ]
            .iter()
            .any(|key| part[*key] != Value::Null)
        {
            return Err(ServerConversationError::invalid());
        }
        let metadata = part["metadata"]
            .as_object()
            .ok_or_else(ServerConversationError::invalid)?;
        for (key, value) in metadata {
            if !match key.as_str() {
                "status" | "code" => value.as_str().is_some_and(|text| identifier(text, 128)),
                "retryable" => value.is_boolean(),
                _ => false,
            } {
                return Err(ServerConversationError::invalid());
            }
        }
        let text = part["content"]
            .as_str()
            .ok_or_else(ServerConversationError::invalid)?;
        if text.trim().is_empty() || text.len() > 160000 {
            return Err(ServerConversationError::invalid());
        }
        let live=part["part_type"]=="text" && output["metadata"]["response_kind"]!="error";
        let mut chunk = String::new();
        let mut units = 0;
        for character in text.chars() {
            if units + character.len_utf16() > 4000 {
                if !chunk.trim().is_empty() {
                    texts.push((std::mem::take(&mut chunk),live));
                } else {
                    chunk.clear();
                }
                units = 0;
            }
            units += character.len_utf16();
            chunk.push(character);
        }
        if !chunk.trim().is_empty() {
            texts.push((chunk,live));
        }
        if texts.len() > 40 {
            return Err(ServerConversationError::invalid());
        }
    }
    Ok(texts)
}

fn exact_fields(
    map: &serde_json::Map<String, Value>,
    fields: &[&str],
) -> Result<(), ServerConversationError> {
    if map.len() != fields.len() || fields.iter().any(|field| !map.contains_key(*field)) {
        return Err(ServerConversationError::invalid());
    }
    Ok(())
}

#[cfg(test)]
#[path = "conversation_personal_relay_tests.rs"]
mod tests;
