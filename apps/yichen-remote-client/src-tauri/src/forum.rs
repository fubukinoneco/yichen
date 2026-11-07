use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use yichen_contracts::{RemoteRequestEffect, RemoteWireRequest, ServerForumBoard, ServerForumPost,
    ServerForumThreadSummary, WorkspaceRemoteCapabilityInvokeRequest};
use yichen_interconnect::client::*;

use crate::{FeedbackStage, state::{ConnectionStatus, RemoteClient, SourceSelection}};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadCursor { pub updated_at_unix_ms: u64, pub thread_id: String }
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostCursor { pub created_at_unix_ms: u64, pub post_id: String }

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForumBoards { pub boards: Vec<ServerForumBoard> }
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForumThreads { pub threads: Vec<ServerForumThreadSummary>, pub has_more_threads: bool, pub next_cursor: Option<ThreadCursor> }
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForumPosts { pub thread: ServerForumThreadSummary, pub posts: Vec<ServerForumPost>, pub has_more_posts: bool, pub next_cursor: Option<PostCursor> }

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForumRead {
    Boards {},
    Threads { board_id: String, cursor: Option<ThreadCursor> },
    Posts { thread_id: String, cursor: Option<PostCursor> },
}

impl ForumRead {
    pub(crate) fn invocation(&self, workspace: &str) -> Result<WorkspaceRemoteCapabilityInvokeRequest, &'static str> {
        let (action, arguments) = match self {
            Self::Boards {} => ("forum.boards_list", json!({})),
            Self::Threads { board_id, cursor } => {
                identifier(board_id)?;
                if let Some(cursor) = cursor { identifier(&cursor.thread_id)?; if cursor.updated_at_unix_ms == 0 { return Err("client.forum_arguments_invalid"); } }
                ("forum.threads_list", json!({"board_id": board_id, "limit": 30,
                    "before_updated_at_unix_ms": cursor.as_ref().map(|cursor| cursor.updated_at_unix_ms),
                    "before_thread_id": cursor.as_ref().map(|cursor| &cursor.thread_id)}))
            }
            Self::Posts { thread_id, cursor } => {
                identifier(thread_id)?;
                if let Some(cursor) = cursor { identifier(&cursor.post_id)?; if cursor.created_at_unix_ms == 0 { return Err("client.forum_arguments_invalid"); } }
                ("forum.thread_get", json!({"thread_id": thread_id, "post_limit": 5,
                    "after_created_at_unix_ms": cursor.as_ref().map(|cursor| cursor.created_at_unix_ms),
                    "after_post_id": cursor.as_ref().map(|cursor| &cursor.post_id)}))
            }
        };
        let request = WorkspaceRemoteCapabilityInvokeRequest { workspace_id: workspace.into(), content_id: "server.forum".into(),
            action: action.into(), effect: RemoteRequestEffect::ReadOnly, idempotency_key: None, arguments };
        request.validate().map_err(|_| "client.forum_arguments_invalid")?;
        Ok(request)
    }

    fn validate_result(&self, data: &Value) -> Result<(), &'static str> {
        let invalid = "remote.capability_response_invalid";
        match self {
            Self::Boards {} => {
                let result: ForumBoards = serde_json::from_value(data.clone()).map_err(|_| invalid)?;
                for board in result.boards { board.validate().map_err(|_| invalid)?; }
            }
            Self::Threads { board_id, cursor } => {
                let result: ForumThreads = serde_json::from_value(data.clone()).map_err(|_| invalid)?;
                if result.threads.len() > 30 || result.has_more_threads != result.next_cursor.is_some() { return Err(invalid); }
                for thread in &result.threads {
                    thread.validate().map_err(|_| invalid)?;
                    if thread.board_id != *board_id || cursor.as_ref().is_some_and(|cursor|
                        (thread.updated_at_unix_ms, thread.thread_id.as_str()) >= (cursor.updated_at_unix_ms, cursor.thread_id.as_str())) { return Err(invalid); }
                }
                if let Some(next) = result.next_cursor {
                    if !result.threads.last().is_some_and(|last| last.thread_id == next.thread_id && last.updated_at_unix_ms == next.updated_at_unix_ms) { return Err(invalid); }
                }
            }
            Self::Posts { thread_id, cursor } => {
                let result: ForumPosts = serde_json::from_value(data.clone()).map_err(|_| invalid)?;
                result.thread.validate().map_err(|_| invalid)?;
                if result.thread.thread_id != *thread_id || result.posts.len() > 5 || result.has_more_posts != result.next_cursor.is_some() { return Err(invalid); }
                for post in &result.posts {
                    post.validate().map_err(|_| invalid)?;
                    if post.thread_id != *thread_id || cursor.as_ref().is_some_and(|cursor|
                        (post.created_at_unix_ms, post.post_id.as_str()) <= (cursor.created_at_unix_ms, cursor.post_id.as_str())) { return Err(invalid); }
                }
                if let Some(next) = result.next_cursor {
                    if !result.posts.last().is_some_and(|last| last.post_id == next.post_id && last.created_at_unix_ms == next.created_at_unix_ms) { return Err(invalid); }
                }
            }
        }
        Ok(())
    }
}

fn identifier(value: &str) -> Result<(), &'static str> {
    if value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && !value.bytes().all(|byte| byte == b'0') { Ok(()) } else { Err("client.forum_arguments_invalid") }
}

impl RemoteClient {
    pub fn forum_read(&self, selection: &SourceSelection, read: ForumRead) -> Result<Value, ClientError> {
        let _work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        let workspace = &scope.workspace_id;
        let invocation = read.invocation(workspace)?;
        let started = std::time::Instant::now();
        let result = read_with_reauthentication(
            || self.authenticated_session(&scope, None),
            |session| {
                self.check(&scope)?;
                if !self.core.inner.lock().map_err(|_| "client.state_unavailable")?
                    .sources.get(workspace).is_some_and(|source| source.record.forum_available()) {
                    return Err("remote.content_unavailable".into());
                }
                let request = capability_request(&invocation, session, "forum.read", unix_time_ms()?)?;
                let mut connection = self.checkout(&scope, session)?;
                let response = exchange(&mut connection, RemoteWireRequest::Session { request: Box::new(request.clone()) })?;
                let result = capability_result(&request, &invocation, response)?;
                read.validate_result(&result.data)?;
                let mut inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
                Self::check_locked(&inner, &scope)?;
                self.core.sessions.mark_success(session, unix_time_ms()?)?;
                if let Some(source) = inner.sources.get_mut(workspace) { source.status = ConnectionStatus::Connected; }
                connection.finish_success();
                Ok(result.data)
            },
            |session| { self.check(&scope)?; if self.core.sessions.invalidate_if_current(session)? { self.core.pool.invalidate_source(workspace); } Ok(()) },
        );
        if let Err(error) = &result { self.record_failure(&scope, error.code()); }
        self.core.diagnostics.record(FeedbackStage::Forum, result.as_ref().map(|_| ()).map_err(|error| error.code()),
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        result
    }
}
