use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use yichen_contracts::{RemoteAuthenticatedSession, ServerConversationDirectoryPage, ServerConversationMessage,
    ServerConversationMessagePage, ServerConversationMessageSendResult, ServerConversationReadResult,
    ServerConversationThreadKind, ServerConversationThreadPage};

use super::{ConversationMutation, ConversationRead, ConversationTarget, request::PAGE_SIZE};

const INVALID: &str = "remote.capability_response_invalid";

fn decode<T: DeserializeOwned>(data: &Value, field: &str) -> Result<T, &'static str> {
    serde_json::from_value(data.get(field).cloned().ok_or(INVALID)?).map_err(|_| INVALID)
}

// The basic conversation projection reads canonical message fields, not host framework control data.
fn basic_message(value: &Value) -> Result<ServerConversationMessage, &'static str> {
    let fields = ["message_id", "thread_id", "author_member_id", "author_display_name", "author_role_id", "author_role_label",
        "author_role_kind", "reply_to_message_id", "body_text", "thread_sequence", "workspace_event_sequence", "created_at_unix_ms"];
    let mut object = serde_json::Map::new();
    for field in fields { object.insert(field.into(), value.get(field).cloned().ok_or(INVALID)?); }
    serde_json::from_value(Value::Object(object)).map_err(|_| INVALID)
}

impl ConversationRead {
    pub(super) fn validate_result(&self, data: &Value, session: &RemoteAuthenticatedSession) -> Result<Value, &'static str> {
        match self {
            Self::Directory { after_member_id } => {
                let page: ServerConversationDirectoryPage = decode(data, "directory")?;
                page.validate().map_err(|_| INVALID)?;
                for member in &page.members {
                    if after_member_id.as_ref().is_some_and(|after| &member.member_id <= after)
                        || member.is_self != (session.member_id.as_ref() == Some(&member.member_id)) { return Err(INVALID); }
                }
                if page.next_after_member_id.as_ref().is_some_and(|next| page.members.last().map(|member| &member.member_id) != Some(next)) {
                    return Err(INVALID);
                }
                Ok(json!({"directory": page}))
            }
            Self::Threads { cursor } => {
                let page: ServerConversationThreadPage = decode(data, "thread_page")?;
                page.validate().map_err(|_| INVALID)?;
                if page.threads.len() > PAGE_SIZE as usize { return Err(INVALID); }
                if let Some(cursor) = cursor {
                    if cursor.snapshot_workspace_event_sequence != page.snapshot_workspace_event_sequence { return Err(INVALID); }
                    for thread in &page.threads {
                        let event = thread.latest_workspace_event_sequence;
                        if event > cursor.before_workspace_event_sequence
                            || (event == cursor.before_workspace_event_sequence && thread.thread_id <= cursor.before_thread_id) { return Err(INVALID); }
                    }
                }
                if let Some(next) = &page.next_before_thread_id {
                    if !page.threads.last().is_some_and(|last| &last.thread_id == next
                        && Some(last.latest_workspace_event_sequence) == page.next_before_workspace_event_sequence) { return Err(INVALID); }
                }
                Ok(json!({"thread_page": page}))
            }
            Self::Messages { thread_id, before_thread_sequence } => {
                let raw = data.get("message_page").ok_or(INVALID)?;
                let messages = raw.get("messages").and_then(Value::as_array).ok_or(INVALID)?.iter()
                    .map(basic_message).collect::<Result<Vec<_>, _>>()?;
                let page = ServerConversationMessagePage { thread_id: raw.get("thread_id").and_then(Value::as_str).ok_or(INVALID)?.into(),
                    messages, next_before_thread_sequence: decode(raw, "next_before_thread_sequence")? };
                page.validate().map_err(|_| INVALID)?;
                if page.thread_id != *thread_id || page.messages.len() > PAGE_SIZE as usize
                    || page.messages.iter().any(|message| before_thread_sequence.is_some_and(|before| message.thread_sequence >= before)) {
                    return Err(INVALID);
                }
                if page.next_before_thread_sequence.is_some()
                    && page.next_before_thread_sequence != page.messages.first().map(|message| message.thread_sequence) { return Err(INVALID); }
                Ok(json!({"message_page": page}))
            }
        }
    }
}

impl ConversationMutation {
    pub(super) fn validate_result(&self, data: &Value, session: &RemoteAuthenticatedSession) -> Result<(), &'static str> {
        match self {
            Self::Send { target, reply_to_message_id, body_text, .. } => {
                let result: ServerConversationMessageSendResult = decode(data, "result")?;
                result.validate().map_err(|_| INVALID)?;
                if Some(&result.message.author_member_id) != session.member_id.as_ref()
                    || result.message.body_text != *body_text || result.message.reply_to_message_id != *reply_to_message_id { return Err(INVALID); }
                let matches = match target {
                    ConversationTarget::PublicRoom {} => result.thread.kind == ServerConversationThreadKind::PublicRoom,
                    ConversationTarget::DirectMember { member_id } => result.thread.kind == ServerConversationThreadKind::Direct
                        && result.thread.peer_member_id.as_ref() == Some(member_id),
                    ConversationTarget::Group { thread_id } => result.thread.kind == ServerConversationThreadKind::Group
                        && result.thread.thread_id == *thread_id,
                };
                if !matches { return Err(INVALID); }
            }
            Self::Read { thread_id, last_read_thread_sequence, .. } => {
                let result: ServerConversationReadResult = decode(data, "result")?;
                result.validate().map_err(|_| INVALID)?;
                if result.thread_id != *thread_id || result.last_read_thread_sequence < *last_read_thread_sequence { return Err(INVALID); }
            }
        }
        Ok(())
    }
}
