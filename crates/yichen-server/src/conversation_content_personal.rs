use super::*;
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
        let page =
            self.personal_history(principal, admission, conversation_id, cursor, limit, now)?;
        self.personal_transaction(principal,admission,now,|tx,context| {
            load_personal_thread(tx,context,conversation_id,false)?;
            let mut entries=Vec::new();
            for message in page.messages.iter().rev() {
                let content=content::load_content(tx,&context.scope_id,&message.message_id,&message.body)?;
                let sequence:i64=tx.query_one("SELECT thread_sequence FROM yichen_server.conversation_messages WHERE workspace_id=$1 AND message_id=$2 AND thread_id=$3",
                    &[&context.scope_id,&message.message_id,&conversation_id]).map_err(|_|ServerConversationError::database())?.get(0);
                entries.push((PersonalConversationContentMessageV1 {message:message.clone(),content},sequence));
            }
            let mut has_more=page.next_cursor.is_some();
            loop {
                let result=PersonalConversationContentHistoryV1 {version:1,messages:entries.iter().rev().map(|entry|entry.0.clone()).collect(),
                    next_cursor:has_more.then(||entries.last().map(|entry|entry.1.to_string())).flatten()};
                if serialized_len(&result)?<=PERSONAL_PAGE_BYTES {return Ok(result);}
                entries.pop();has_more=true;
                if entries.is_empty() {return Err(ServerConversationError::corrupt());}
            }
        })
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
                if saved!=fingerprint {return Err(personal_conflict());}
                let content=content::load_content(tx,&context.scope_id,&message.message_id,&message.body)?;
                return Ok(PersonalConversationContentReceiptV1::Published {version:1,mutation_id:request.mutation_id.clone(),request_fingerprint:fingerprint.clone(),message:PersonalConversationContentMessageV1 {message,content}});
            }
            sessions::require_managed_send(tx, &context.scope_id, &context.human_actor_id, &request.conversation_id, false)?;
            let thread=load_personal_thread(tx,context,&request.conversation_id,true)?;
            self.check_direct_ai_send(tx,&context.scope_id,&thread,&context.human_actor_id)?;
            let message=insert_conversation_message(&self.crypto,tx,ConversationAuthorSnapshot {scope_id:context.scope_id.clone(),actor_id:context.human_actor_id.clone(),
                kind:"human".into(),display_name:request.author.display_name.clone(),role:None,native_principal_id:Some(principal.native_principal_id.clone()),
                source_device_id:Some(principal.device_id.clone()),source_workspace_id:Some(principal.source_workspace_id.clone()),avatar_data_url:request.author.avatar_data_url.clone()},
                &thread,None,request.body.clone(),now)?;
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
