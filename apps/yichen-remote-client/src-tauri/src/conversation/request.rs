use serde::{Deserialize, Serialize};
use serde_json::json;
use yichen_contracts::{RemoteAuthenticatedSession, RemoteAuthenticatedSessionKind, RemoteRequestEffect,
    ServerConversationDirectoryRequest, ServerConversationMessageSendRequest, ServerConversationMessagesRequest,
    ServerConversationMessageTarget, ServerConversationReadRequest, ServerConversationSessionRequest,
    ServerConversationThreadListRequest, WorkspaceRemoteCapabilityInvokeRequest,
    SERVER_CONVERSATION_MAX_DIRECTORY_PAGE_SIZE};

pub(super) const INVALID: &str = "client.conversation_arguments_invalid";
pub(super) const PAGE_SIZE: u32 = 50;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConversationThreadCursor {
    pub snapshot_workspace_event_sequence: u64,
    pub before_workspace_event_sequence: u64,
    pub before_thread_id: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConversationRead {
    Directory { after_member_id: Option<String> },
    Threads { cursor: Option<ConversationThreadCursor> },
    Messages { thread_id: String, before_thread_sequence: Option<u64> },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConversationTarget {
    PublicRoom {},
    DirectMember { member_id: String },
    Group { thread_id: String },
}

impl ConversationTarget {
    pub(super) fn target(&self) -> ServerConversationMessageTarget {
        match self {
            Self::PublicRoom {} => ServerConversationMessageTarget::PublicRoom,
            Self::DirectMember { member_id } => ServerConversationMessageTarget::DirectMember { member_id: member_id.clone() },
            Self::Group { thread_id } => ServerConversationMessageTarget::Group { thread_id: thread_id.clone() },
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConversationMutation {
    Send { mutation_id: String, target: ConversationTarget, reply_to_message_id: Option<String>, body_text: String },
    Read { mutation_id: String, thread_id: String, last_read_thread_sequence: u64 },
}

pub(super) fn conversation_session(session: &RemoteAuthenticatedSession) -> Result<ServerConversationSessionRequest, &'static str> {
    if session.kind != RemoteAuthenticatedSessionKind::ServerMember { return Err(INVALID); }
    let session = ServerConversationSessionRequest { workspace_id: session.workspace_id.clone(),
        session_id: session.session_id.clone(), member_id: session.member_id.clone().ok_or(INVALID)?,
        session_policy_generation: session.policy_generation };
    session.validate().map_err(|_| INVALID)?;
    Ok(session)
}

impl ConversationRead {
    pub(crate) fn invocation(&self, authenticated: &RemoteAuthenticatedSession, now: u64)
        -> Result<WorkspaceRemoteCapabilityInvokeRequest, &'static str> {
        let session = conversation_session(authenticated)?;
        let (action, arguments) = match self {
            Self::Directory { after_member_id } => {
                ServerConversationDirectoryRequest { session, after_member_id: after_member_id.clone(),
                    limit: SERVER_CONVERSATION_MAX_DIRECTORY_PAGE_SIZE, now_unix_ms: now }.validate().map_err(|_| INVALID)?;
                ("conversation.directory", json!({"after_member_id": after_member_id, "limit": SERVER_CONVERSATION_MAX_DIRECTORY_PAGE_SIZE}))
            }
            Self::Threads { cursor } => {
                let (snapshot, before, id) = cursor.as_ref().map(|cursor| (Some(cursor.snapshot_workspace_event_sequence),
                    Some(cursor.before_workspace_event_sequence), Some(cursor.before_thread_id.clone()))).unwrap_or_default();
                ServerConversationThreadListRequest { session, snapshot_workspace_event_sequence: snapshot,
                    before_workspace_event_sequence: before, before_thread_id: id.clone(), limit: PAGE_SIZE, now_unix_ms: now }
                    .validate().map_err(|_| INVALID)?;
                if before.is_some_and(|before| snapshot.is_some_and(|snapshot| before > snapshot)) { return Err(INVALID); }
                ("conversation.threads_list", json!({"snapshot_workspace_event_sequence": snapshot,
                    "before_workspace_event_sequence": before, "before_thread_id": id, "limit": PAGE_SIZE}))
            }
            Self::Messages { thread_id, before_thread_sequence } => {
                ServerConversationMessagesRequest { session, thread_id: thread_id.clone(),
                    before_thread_sequence: *before_thread_sequence, limit: PAGE_SIZE, now_unix_ms: now }.validate().map_err(|_| INVALID)?;
                ("conversation.messages_list", json!({"thread_id": thread_id, "before_thread_sequence": before_thread_sequence, "limit": PAGE_SIZE}))
            }
        };
        let invocation = WorkspaceRemoteCapabilityInvokeRequest { workspace_id: authenticated.workspace_id.clone(),
            content_id: "server.conversation".into(), action: action.into(), effect: RemoteRequestEffect::ReadOnly,
            idempotency_key: None, arguments };
        invocation.validate().map_err(|_| INVALID)?;
        Ok(invocation)
    }
}

impl ConversationMutation {
    pub(crate) fn invocation(&self, authenticated: &RemoteAuthenticatedSession, now: u64)
        -> Result<WorkspaceRemoteCapabilityInvokeRequest, &'static str> {
        let session = conversation_session(authenticated)?;
        let (action, mutation_id, arguments) = match self {
            Self::Send { mutation_id, target, reply_to_message_id, body_text } => {
                let target = target.target();
                ServerConversationMessageSendRequest { session, mutation_id: mutation_id.clone(), target: target.clone(),
                    reply_to_message_id: reply_to_message_id.clone(), body_text: body_text.clone(), created_at_unix_ms: now }
                    .validate().map_err(|_| INVALID)?;
                ("conversation.message_send", mutation_id, json!({"mutation_id": mutation_id, "target": target,
                    "reply_to_message_id": reply_to_message_id, "body_text": body_text}))
            }
            Self::Read { mutation_id, thread_id, last_read_thread_sequence } => {
                ServerConversationReadRequest { session, mutation_id: mutation_id.clone(), thread_id: thread_id.clone(),
                    last_read_thread_sequence: *last_read_thread_sequence, updated_at_unix_ms: now }.validate().map_err(|_| INVALID)?;
                ("conversation.read_update", mutation_id, json!({"mutation_id": mutation_id, "thread_id": thread_id,
                    "last_read_thread_sequence": last_read_thread_sequence}))
            }
        };
        let invocation = WorkspaceRemoteCapabilityInvokeRequest { workspace_id: authenticated.workspace_id.clone(),
            content_id: "server.conversation".into(), action: action.into(), effect: RemoteRequestEffect::Mutation,
            idempotency_key: Some(mutation_id.clone()), arguments };
        invocation.validate().map_err(|_| INVALID)?;
        Ok(invocation)
    }
}
