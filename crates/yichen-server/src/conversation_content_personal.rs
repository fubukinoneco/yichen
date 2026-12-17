use super::*;
use super::super::publication::{self, ConversationMessageParts};
use yichen_contracts::{
    ConversationContentV1, ConversationMediaPublicationV1, pdi_relay_canonical_sha256,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationContentPublishV1 {
    pub version: u16,
    pub request: PersonalConversationPublish,
    pub content: ConversationContentV1,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationContentMessageV1 {
    pub message: PersonalConversationMessage,
    pub content: ConversationContentV1,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationContentHistoryV1 {
    pub version: u16,
    pub messages: Vec<PersonalConversationContentMessageV1>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationPresentationCapabilitiesV1 {
    pub version: u16,
    pub reply_to_message_id: bool,
    pub message_parts: bool,
}

impl PersonalConversationPresentationCapabilitiesV1 {
    pub const fn supported() -> Self {
        Self { version: 1, reply_to_message_id: true, message_parts: true }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationPresentationHistoryV1 {
    pub version: u16,
    pub messages: Vec<PersonalConversationContentMessageV1>,
    pub next_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "ConversationMessageParts::is_empty")]
    pub message_parts: ConversationMessageParts,
}

impl PersonalConversationPresentationHistoryV1 {
    pub fn validate_for(
        &self,
        conversation_id: &str,
        cursor: Option<&str>,
        limit: u16,
    ) -> Result<(), ServerConversationError> {
        let before = personal_history_cursor(conversation_id, cursor, limit)?;
        let next = personal_history_cursor(conversation_id, self.next_cursor.as_deref(), limit)?;
        let mut ids = std::collections::BTreeSet::new();
        let mut ai_ids = std::collections::BTreeSet::new();
        if self.version != 1
            || self.messages.len() > usize::from(limit)
            || next.is_some_and(|next| self.messages.is_empty() || before.is_some_and(|before| next >= before))
        {
            return Err(ServerConversationError::corrupt());
        }
        for entry in &self.messages {
            let message = &entry.message;
            if message.conversation_id != conversation_id
                || !lower_hex(&message.message_id, 32)
                || !ids.insert(message.message_id.as_str())
                || !message.has_valid_reply_target_id()
                || entry.content.validate_message().is_err()
                || entry.content.legacy_body() != message.body
            {
                return Err(ServerConversationError::corrupt());
            }
            if message.author.actor_kind == PersonalConversationActorKind::Ai {
                ai_ids.insert(message.message_id.as_str());
            }
        }
        if self.message_parts.iter().any(|(id, part)| !ai_ids.contains(id.as_str()) || !part.is_valid())
            || serialized_len(self)? > PERSONAL_PAGE_BYTES
        {
            return Err(ServerConversationError::corrupt());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum PersonalConversationContentReceiptV1 {
    Published {
        version: u16,
        mutation_id: String,
        request_fingerprint: String,
        message: PersonalConversationContentMessageV1,
    },
    NotFound {
        version: u16,
        mutation_id: String,
        request_fingerprint: String,
    },
}

impl PostgresConversationStore {
    pub fn personal_content_history<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        conversation_id: &str,
        cursor: Option<&str>,
        limit: u16,
        now: u64,
    ) -> Result<PersonalConversationContentHistoryV1, ServerConversationError> {
        let before = personal_history_cursor(conversation_id, cursor, limit)?;
        let page = self.personal_transaction(principal, admission, now, |tx, context| {
            read_personal_content_page(tx, context, conversation_id, before, limit, false)
        })?;
        Ok(PersonalConversationContentHistoryV1 {
            version: page.version,
            messages: page.messages,
            next_cursor: page.next_cursor,
        })
    }

    pub fn personal_presentation_history<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        conversation_id: &str,
        cursor: Option<&str>,
        limit: u16,
        now: u64,
    ) -> Result<PersonalConversationPresentationHistoryV1, ServerConversationError> {
        let before = personal_history_cursor(conversation_id, cursor, limit)?;
        if now == 0 {
            return Err(ServerConversationError::invalid());
        }
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| ServerConversationError::database())?;
        tx.batch_execute("SET LOCAL transaction_timeout='5s'; SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s'")
            .map_err(|_| ServerConversationError::database())?;
        let context = existing_personal_context(&mut tx, principal)?;
        let page = read_personal_content_page(&mut tx, &context, conversation_id, before, limit, true)?;
        let _guard = admission.enter(principal)?;
        tx.commit().map_err(|_| ServerConversationError::database())?;
        Ok(page)
    }

    pub fn personal_content_publish<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        value: &PersonalConversationContentPublishV1,
        now: u64,
    ) -> Result<PersonalConversationContentReceiptV1, ServerConversationError> {
        let request = &value.request;
        validate_human_publish(principal, request)?;
        value
            .content
            .validate_message()
            .map_err(|_| ServerConversationError::invalid())?;
        if value.version != 1 || value.content.legacy_body() != request.body {
            return Err(ServerConversationError::invalid());
        }
        let fingerprint =
            pdi_relay_canonical_sha256(value).map_err(|_| ServerConversationError::invalid())?;
        let mut live = None;
        let result=self.personal_transaction(principal,admission,now,|tx,context| {
            lock_personal_mutation(tx,context,"human",&request.mutation_id)?;
            if let Some((saved,message))=personal_human_receipt(tx,context,principal,&request.mutation_id)? {
                if saved!=fingerprint || !request.matches_message(&message) {return Err(personal_conflict());}
                let content=content::load_content(tx,&context.scope_id,&message.message_id,&message.body)?;
                return Ok(PersonalConversationContentReceiptV1::Published {version:1,mutation_id:request.mutation_id.clone(),request_fingerprint:fingerprint.clone(),message:PersonalConversationContentMessageV1 {message,content}});
            }
            sessions::require_managed_send(tx, &context.scope_id, &context.human_actor_id, &request.conversation_id, false)?;
            let thread=load_personal_thread(tx,context,&request.conversation_id,true)?;
            self.check_direct_ai_send(tx,&context.scope_id,&thread,&context.human_actor_id)?;
            if let Some(reply_to) = &request.reply_to_message_id {
                ensure_reply_in_thread(tx, &thread.thread_id, reply_to)?;
            }
            let message=insert_conversation_message(&self.crypto,tx,ConversationAuthorSnapshot {scope_id:context.scope_id.clone(),actor_id:context.human_actor_id.clone(),
                kind:"human".into(),display_name:request.author.display_name.clone(),role:None,native_principal_id:Some(principal.native_principal_id.clone()),
                source_device_id:Some(principal.device_id.clone()),source_workspace_id:Some(principal.source_workspace_id.clone()),avatar_data_url:request.author.avatar_data_url.clone()},
                &thread,request.reply_to_message_id.clone(),request.body.clone(),now)?;
            content::pin_content(tx,&context.scope_id,&context.human_actor_id,&thread.thread_id,&message.message_id,
                &ConversationMediaPublicationV1::Human {mutation_id:request.mutation_id.clone()},&value.content)?;
            tx.execute("INSERT INTO yichen_server.conversation_mutation_receipts (workspace_id,actor_id,native_source_workspace_id,native_principal_id,mutation_id,request_fingerprint,message_id) VALUES($1,$2,$3,$4,$5,$6,$7)",
                &[&context.scope_id,&context.human_actor_id,&principal.source_workspace_id,&principal.native_principal_id,&request.mutation_id,&fingerprint,&message.message_id]).map_err(|_|ServerConversationError::database())?;
            let key=personal_live_scope_key(&principal.host,&context.scope_id)?;
            live=message.live_body(&principal.host.source_workspace_id,yichen_contracts::BeichenActivityChannel::PersonalFramework).map(|body|(key,body));
            Ok(PersonalConversationContentReceiptV1::Published {version:1,mutation_id:request.mutation_id.clone(),request_fingerprint:fingerprint.clone(),
                message:PersonalConversationContentMessageV1 {message:stored_personal_message(message,Some(request.mutation_id.clone()))?,content:value.content.clone()}})
        })?;
        if let Some((key, body)) = live {
            crate::live_conversation::publish_committed_body(&key, body);
        }
        Ok(result)
    }

    pub fn personal_content_receipt<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        mutation_id: &str,
        expected_fingerprint: &str,
        now: u64,
    ) -> Result<PersonalConversationContentReceiptV1, ServerConversationError> {
        if !identifier(mutation_id, 256) || !lower_hex(expected_fingerprint, 64) {
            return Err(ServerConversationError::invalid());
        }
        self.personal_transaction(principal, admission, now, |tx, context| {
            match personal_human_receipt(tx, context, principal, mutation_id)? {
                None => Ok(PersonalConversationContentReceiptV1::NotFound {
                    version: 1,
                    mutation_id: mutation_id.into(),
                    request_fingerprint: expected_fingerprint.into(),
                }),
                Some((fingerprint, message)) => {
                    if fingerprint != expected_fingerprint {
                        return Err(personal_conflict());
                    }
                    let content = content::load_content(
                        tx,
                        &context.scope_id,
                        &message.message_id,
                        &message.body,
                    )?;
                    Ok(PersonalConversationContentReceiptV1::Published {
                        version: 1,
                        mutation_id: mutation_id.into(),
                        request_fingerprint: fingerprint,
                        message: PersonalConversationContentMessageV1 { message, content },
                    })
                }
            }
        })
    }
}

fn read_personal_content_page(
    tx: &mut Transaction<'_>,
    context: &PersonalContext,
    conversation_id: &str,
    before: Option<i64>,
    limit: u16,
    include_presentation: bool,
) -> Result<PersonalConversationPresentationHistoryV1, ServerConversationError> {
    let (rows, has_more) = load_personal_history_rows(tx, context, conversation_id, before, limit)?;
    let ids: Vec<_> = rows.iter().map(|(message, _)| message.message_id.clone()).collect();
    let mut page = PersonalConversationPresentationHistoryV1 {
        version: 1,
        messages: Vec::with_capacity(rows.len()),
        next_cursor: None,
        message_parts: ConversationMessageParts::new(),
    };
    if ids.is_empty() {
        return Ok(page);
    }
    let mut contents = content::load_page_content(tx, &context.scope_id, conversation_id, &ids)?;
    if include_presentation {
        page.message_parts = publication::load_message_parts(tx, &context.scope_id, conversation_id, &ids)?;
    }
    let mut sequences = Vec::with_capacity(rows.len());
    for (mut message, sequence) in rows {
        let (content, stored_sequence) = contents.remove(&message.message_id)
            .ok_or_else(ServerConversationError::corrupt)?;
        if sequence != stored_sequence {
            return Err(ServerConversationError::corrupt());
        }
        if !include_presentation {
            message.reply_to_message_id = None;
        }
        page.messages.push(PersonalConversationContentMessageV1 { message, content });
        sequences.push(sequence);
    }
    fit_personal_content_page(page, &mut sequences, has_more)
}

fn fit_personal_content_page(
    mut page: PersonalConversationPresentationHistoryV1,
    sequences: &mut Vec<i64>,
    mut has_more: bool,
) -> Result<PersonalConversationPresentationHistoryV1, ServerConversationError> {
    loop {
        page.next_cursor = has_more.then(|| sequences.last().map(i64::to_string)).flatten();
        if serialized_len(&page)? <= PERSONAL_PAGE_BYTES {
            page.messages.reverse();
            return Ok(page);
        }
        // Keep the newest prefix and project metadata only for retained rows.
        let removed = page.messages.pop().ok_or_else(ServerConversationError::corrupt)?;
        page.message_parts.remove(&removed.message.message_id);
        sequences.pop();
        if page.messages.is_empty() {
            return Err(ServerConversationError::corrupt());
        }
        has_more = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::super::publication::ConversationMessagePart;

    #[test]
    fn personal_reply_presentation_v1_bounds_the_page_and_drops_only_trimmed_metadata() {
        let conversation_id = "a".repeat(32);
        let mut result = PersonalConversationPresentationHistoryV1 {
            version: 1, messages: Vec::new(), next_cursor: None, message_parts: ConversationMessageParts::new(),
        };
        let mut sequences: Vec<i64> = (1..=12).rev().collect();
        let body = "\u{1f600}".repeat(1900);
        for sequence in &sequences {
            let message_id = format!("{sequence:032x}");
            let reply_to_message_id = (*sequence > 1).then(|| format!("{:032x}", *sequence - 1));
            result.messages.push(PersonalConversationContentMessageV1 {
                message: PersonalConversationMessage {
                    message_id: message_id.clone(),
                    mutation_id: None,
                    conversation_id: conversation_id.clone(),
                    reply_to_message_id,
                    body: body.clone(),
                    created_at_ms: *sequence as u64,
                    author: PersonalConversationAuthor {
                        actor_id: "b".repeat(32), actor_kind: PersonalConversationActorKind::Ai,
                        display_name: "Bot".into(), source_device_id: "c".repeat(32),
                        source_workspace_id: "local".into(), avatar_data_url: None,
                    },
                },
                content: ConversationContentV1::from_legacy_text(&message_id, &body),
            });
            result.message_parts.insert(message_id, ConversationMessagePart {
                response_id: "f".repeat(32), response_ordinal: (*sequence - 1) as u16,
                response_segment_count: 12, response_delivery_status: "delivered".into(),
            });
        }
        assert!(serialized_len(&result).unwrap() > PERSONAL_PAGE_BYTES);
        let first_id = format!("{:032x}", 1);
        let trimmed_metadata = result.message_parts[&first_id].clone();
        let page = fit_personal_content_page(result, &mut sequences, false).unwrap();
        page.validate_for(&conversation_id, None, 40).unwrap();
        assert!(page.messages.len() < 12);
        let oldest = &page.messages[0].message;
        assert_eq!(page.next_cursor, Some(oldest.created_at_ms.to_string()));
        assert_eq!(page.messages.last().unwrap().message.created_at_ms, 12);
        assert_eq!(page.message_parts.len(), page.messages.len());
        assert!(oldest.reply_to_message_id.is_some(), "an older legitimate anchor may be off-page");
        let mut off_page = page.clone();
        off_page.message_parts.insert(first_id, trimmed_metadata);
        assert!(off_page.validate_for(&conversation_id, None, 40).is_err());
        assert!(page.validate_for(&conversation_id, page.next_cursor.as_deref(), 40).is_err());
    }
}
