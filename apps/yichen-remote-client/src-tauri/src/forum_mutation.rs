use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use yichen_contracts::{RemoteAuthenticatedSession, RemoteAuthenticatedSessionKind, RemoteRequestEffect,
    ServerForumPost, ServerForumReplyCreateRequest, ServerForumSessionRequest, ServerForumThreadCreateRequest,
    ServerForumThreadSummary, WorkspaceRemoteCapabilityInvokeRequest, WorkspaceRemoteCapabilityInvokeResult};
use yichen_interconnect::client::ClientError;

use crate::{RemoteClient, SourceSelection, capability::Module};

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForumMutation {
    CreateThread { mutation_id: String, board_id: String, title: String, body_text: String, tag_ids: Vec<String> },
    Reply { mutation_id: String, thread_id: String, parent_post_id: Option<String>, quote_post_id: Option<String>, body_text: String },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForumThreadCreated { pub thread: ServerForumThreadSummary, pub first_post: ServerForumPost }

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForumReplyCreated { pub post: ServerForumPost }

impl ForumMutation {
    pub(crate) fn invocation(&self, authenticated: &RemoteAuthenticatedSession, now: u64)
        -> Result<WorkspaceRemoteCapabilityInvokeRequest, &'static str> {
        let invalid = "client.forum_arguments_invalid";
        if authenticated.kind != RemoteAuthenticatedSessionKind::ServerMember { return Err(invalid); }
        let session = ServerForumSessionRequest { workspace_id: authenticated.workspace_id.clone(), session_id: authenticated.session_id.clone(),
            member_id: authenticated.member_id.clone().ok_or(invalid)?, session_policy_generation: authenticated.policy_generation };
        let (action, key, arguments) = match self {
            Self::CreateThread { mutation_id, board_id, title, body_text, tag_ids } => {
                ServerForumThreadCreateRequest { session, board_id: board_id.clone(), title: title.clone(), body_text: body_text.clone(),
                    tag_ids: tag_ids.clone(), resource_quotes: Vec::new(), created_at_unix_ms: now }.validate().map_err(|_| invalid)?;
                ("forum.thread_create", mutation_id, json!({"board_id": board_id, "title": title, "body_text": body_text, "tag_ids": tag_ids}))
            }
            Self::Reply { mutation_id, thread_id, parent_post_id, quote_post_id, body_text } => {
                ServerForumReplyCreateRequest { session, thread_id: thread_id.clone(), parent_post_id: parent_post_id.clone(),
                    quote_post_id: quote_post_id.clone(), body_text: body_text.clone(), resource_quotes: Vec::new(), created_at_unix_ms: now }
                    .validate().map_err(|_| invalid)?;
                ("forum.reply_create", mutation_id, json!({"thread_id": thread_id, "parent_post_id": parent_post_id,
                    "quote_post_id": quote_post_id, "body_text": body_text}))
            }
        };
        let request = WorkspaceRemoteCapabilityInvokeRequest { workspace_id: authenticated.workspace_id.clone(), content_id: "server.forum".into(),
            action: action.into(), effect: RemoteRequestEffect::Mutation, idempotency_key: Some(key.clone()), arguments };
        request.validate().map_err(|_| invalid)?;
        Ok(request)
    }

    pub(crate) fn validate_result(&self, data: &Value, session: &RemoteAuthenticatedSession) -> Result<(), &'static str> {
        let invalid = "remote.capability_response_invalid";
        match self {
            Self::CreateThread { board_id, title, body_text, tag_ids, .. } => {
                let result: ForumThreadCreated = serde_json::from_value(data.clone()).map_err(|_| invalid)?;
                result.thread.validate().and_then(|()| result.first_post.validate()).map_err(|_| invalid)?;
                if result.thread.board_id != *board_id || result.thread.title != *title || result.thread.tag_ids != *tag_ids
                    || Some(&result.thread.author_member_id) != session.member_id.as_ref()
                    || Some(&result.first_post.author_member_id) != session.member_id.as_ref()
                    || result.thread.thread_id != result.first_post.thread_id || result.first_post.body_text != *body_text
                    || result.first_post.parent_post_id.is_some() || result.first_post.quote_post_id.is_some()
                    || !result.first_post.resource_quotes.is_empty() { return Err(invalid); }
            }
            Self::Reply { thread_id, parent_post_id, quote_post_id, body_text, .. } => {
                let result: ForumReplyCreated = serde_json::from_value(data.clone()).map_err(|_| invalid)?;
                result.post.validate().map_err(|_| invalid)?;
                if result.post.thread_id != *thread_id || Some(&result.post.author_member_id) != session.member_id.as_ref()
                    || result.post.body_text != *body_text || result.post.parent_post_id != *parent_post_id
                    || result.post.quote_post_id != *quote_post_id || !result.post.resource_quotes.is_empty() { return Err(invalid); }
            }
        }
        Ok(())
    }
}

impl RemoteClient {
    pub fn forum_mutate(&self, selection: &SourceSelection, mutation: ForumMutation) -> Result<WorkspaceRemoteCapabilityInvokeResult, ClientError> {
        let _work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        self.fixed_mutation(&scope, Module::Forum, |session, now| mutation.invocation(session, now),
            |data, session| mutation.validate_result(data, session))
    }
}
