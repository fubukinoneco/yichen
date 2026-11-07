use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{ServerConversationThreadKind, WorkspaceEntryKind, WorkspaceInvitation};
use yichen_interconnect::decode_invitation_code;
use yichen_server::{
    PostgresConversationStore, RemoteHumanDisplayCacheEntry, RemoteHumanDisplayCacheKey,
    RemoteHumanDisplayCacheKind, RemoteHumanDisplayCacheMetadata, RemoteHumanDisplayCacheSnapshot,
    ServerConversationError, ServerConversationErrorKind,
};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::postgres::DesktopPostgresState;
use crate::workspace_connections::WorkspaceConnectionStore;

pub(crate) const READ_COMMAND: &str = "remote_human.display_cache_read";
pub(crate) const WRITE_COMMAND: &str = "remote_human.display_cache_write";
pub(crate) const DROP_COMMAND: &str = "remote_human.display_cache_drop";
pub(crate) const LIST_COMMAND: &str = "remote_human.display_cache_list";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListRequest {
    pub(crate) source_kind: RemoteHumanDisplayCacheKind,
    pub(crate) workspace_id: String,
}

#[derive(Serialize)]
pub(crate) struct ListResult {
    pub(crate) version: u16,
    pub(crate) conversations: Vec<RemoteHumanDisplayCacheEntry>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadRequest {
    pub(crate) source_kind: RemoteHumanDisplayCacheKind,
    pub(crate) workspace_id: String,
    pub(crate) conversation_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WriteRequest {
    pub(crate) source_kind: RemoteHumanDisplayCacheKind,
    pub(crate) workspace_id: String,
    pub(crate) conversation_id: String,
    pub(crate) expected_binding: String,
    pub(crate) messages: Vec<Value>,
    pub(crate) display_title: String,
    pub(crate) conversation_kind: ServerConversationThreadKind,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DropRequest {
    pub(crate) source_kind: RemoteHumanDisplayCacheKind,
    pub(crate) workspace_id: String,
    pub(crate) conversation_id: String,
    pub(crate) expected_binding: String,
}

#[derive(Serialize)]
pub(crate) struct ReadResult {
    pub(crate) version: u16,
    pub(crate) binding_fence: String,
    pub(crate) messages: Vec<Value>,
    pub(crate) anchor_message_id: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct DropResult {
    pub(crate) version: u16,
    pub(crate) dropped: bool,
}

pub(crate) fn list(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    request: &ListRequest,
) -> Result<ListResult, &'static str> {
    let source = ReadRequest {
        source_kind: request.source_kind,
        workspace_id: request.workspace_id.clone(),
        conversation_id: "0".repeat(32),
    };
    with_cache(app, scope, &source, None, |store, key| {
        store.remote_human_display_cache_list(key)
    })
    .map(|(_, conversations)| ListResult {
        version: 1,
        conversations,
    })
}

pub(crate) fn read(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    request: &ReadRequest,
) -> Result<ReadResult, &'static str> {
    with_cache(app, scope, request, None, |store, key| {
        store.remote_human_display_cache_read(key, crate::ipc::unix_time_ms().unwrap_or(1).max(1))
    })
    .map(|(binding, snapshot)| result(binding, snapshot))
}

pub(crate) fn write(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    request: WriteRequest,
) -> Result<ReadResult, &'static str> {
    let source = ReadRequest {
        source_kind: request.source_kind,
        workspace_id: request.workspace_id,
        conversation_id: request.conversation_id,
    };
    with_cache(
        app,
        scope,
        &source,
        Some(&request.expected_binding),
        |store, key| {
            store.remote_human_display_cache_write(
                key,
                request.messages,
                &RemoteHumanDisplayCacheMetadata {
                    display_title: request.display_title,
                    conversation_kind: request.conversation_kind,
                },
                crate::ipc::unix_time_ms().unwrap_or(1).max(1),
            )
        },
    )
    .map(|(binding, snapshot)| result(binding, snapshot))
}

pub(crate) fn drop_cache(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    request: &DropRequest,
) -> Result<DropResult, &'static str> {
    let source = ReadRequest {
        source_kind: request.source_kind,
        workspace_id: request.workspace_id.clone(),
        conversation_id: request.conversation_id.clone(),
    };
    with_cache(
        app,
        scope,
        &source,
        Some(&request.expected_binding),
        |store, key| store.remote_human_display_cache_drop(key),
    )
    .map(|(_, dropped)| DropResult {
        version: 1,
        dropped,
    })
}

fn result(binding_fence: String, snapshot: RemoteHumanDisplayCacheSnapshot) -> ReadResult {
    ReadResult {
        version: snapshot.version,
        binding_fence,
        messages: snapshot.messages,
        anchor_message_id: snapshot.anchor_message_id,
    }
}

struct CapturedCache {
    key: RemoteHumanDisplayCacheKey,
    source_namespace: String,
    binding_fence: String,
}

fn with_cache<R>(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    source: &ReadRequest,
    expected_binding: Option<&str>,
    operation: impl FnOnce(
        &PostgresConversationStore,
        &RemoteHumanDisplayCacheKey,
    ) -> Result<R, ServerConversationError>,
) -> Result<(String, R), &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope)?;
    let captured = capture(scope, source)?;
    if expected_binding.is_some_and(|expected| expected != captured.binding_fence) {
        return Err("remote.request_context_changed");
    }
    let client = app
        .state::<DesktopPostgresState>()
        .connect_local_conversation_owner_for_scope(scope)?;
    check_source(scope, source, &captured)?;
    let store = PostgresConversationStore::new(client);
    let result = {
        let _identity = identity.enter_interconnect_commit(scope)?;
        operation(&store, &captured.key).map_err(cache_error)?
    };
    identity.check_interconnect_scope(scope)?;
    check_source(scope, source, &captured)?;
    Ok((captured.binding_fence, result))
}

fn check_source(
    scope: &AuthenticatedInterconnectScope,
    source: &ReadRequest,
    captured: &CapturedCache,
) -> Result<(), &'static str> {
    if capture(scope, source)?.source_namespace != captured.source_namespace {
        return Err("remote.request_context_changed");
    }
    Ok(())
}

fn capture(
    scope: &AuthenticatedInterconnectScope,
    source: &ReadRequest,
) -> Result<CapturedCache, &'static str> {
    if !lower_hex(&source.conversation_id, 32)
        || source.workspace_id == scope.native.personal_workspace_id
    {
        return Err("conversation.display_cache.request_invalid");
    }
    let known = WorkspaceConnectionStore::load(&scope.profile)?
        .into_iter()
        .find(|connection| connection.workspace_id == source.workspace_id)
        .ok_or("workspace.remote_projection_unavailable")?;
    // Only the already persisted native source binding is consulted. Expired
    // sessions/grants and an offline source do not revoke a local display copy.
    let original_source = match source.source_kind {
        RemoteHumanDisplayCacheKind::Personal => {
            if known.kind != WorkspaceEntryKind::TrustedDevice || known.personal_link_id.is_some() {
                return Err("conversation.display_cache.source_invalid");
            }
            let descriptor = known
                .personal_workspace_descriptor
                .as_ref()
                .ok_or("workspace.remote_projection_unavailable")?;
            let claims = &descriptor.claims;
            if claims.workspace_id != source.workspace_id
                || claims.person_id != scope.native.owner_person_id
                || claims.owner_device_id == scope.native.device_id
                || known.device_id.as_deref() != Some(claims.owner_device_id.as_str())
            {
                return Err("conversation.display_cache.source_invalid");
            }
            json!([
                "personal",
                claims.person_id,
                claims.owner_device_id,
                claims.workspace_id,
                claims.owner_device_public_key
            ])
        }
        RemoteHumanDisplayCacheKind::Server => {
            if known.kind != WorkspaceEntryKind::Server {
                return Err("conversation.display_cache.source_invalid");
            }
            let WorkspaceInvitation::Server { server_license } =
                decode_invitation_code(&known.invitation_code)
                    .map_err(|_| "conversation.display_cache.source_invalid")?
            else {
                return Err("conversation.display_cache.source_invalid");
            };
            let claims = &server_license.claims;
            let card = known
                .member_card
                .as_ref()
                .ok_or("workspace.membership_unavailable")?;
            if claims.workspace_id != source.workspace_id
                || known.server_id.as_deref() != Some(claims.server_id.as_str())
                || card.claims.server_id != claims.server_id
                || card.claims.workspace_id != claims.workspace_id
                || card.claims.person_id != scope.native.owner_person_id
                || !card.claims.allowed_devices.iter().any(|device| {
                    device.device_id == scope.native.device_id
                        && device.device_public_key == scope.device_public_key
                })
            {
                return Err("conversation.display_cache.source_invalid");
            }
            json!([
                "server",
                claims.server_id,
                claims.workspace_id,
                claims.server_public_key,
                card.claims.member_id,
                card.claims.person_id,
                card.claims.account_authorization.is_some()
            ])
        }
    };
    let source_namespace = digest(&json!([
        "yichen.remote-human-display-source.v1",
        scope.native.owner_person_id,
        scope.native.device_id,
        scope.native.native_principal_id,
        scope.native.personal_workspace_id,
        scope.device_public_key,
        scope.profile.workspace_database_key(),
        original_source
    ]))?;
    let binding_fence = digest(&json!([
        "yichen.remote-human-display-request.v1",
        source_namespace,
        scope.epoch,
        scope.identity_public_key,
        source.conversation_id
    ]))?;
    let key = RemoteHumanDisplayCacheKey::from_native_scope(
        scope.native.native_principal_id.clone(),
        source.source_kind,
        source_namespace.clone(),
        source.conversation_id.clone(),
    )
    .map_err(cache_error)?;
    Ok(CapturedCache {
        key,
        source_namespace,
        binding_fence,
    })
}

fn digest(value: &Value) -> Result<String, &'static str> {
    let bytes =
        serde_json::to_vec(value).map_err(|_| "conversation.display_cache.request_invalid")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn cache_error(error: ServerConversationError) -> &'static str {
    match error.kind() {
        ServerConversationErrorKind::InvalidInput => "conversation.display_cache.request_invalid",
        _ => "conversation.display_cache.unavailable",
    }
}

fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_requests_never_accept_browser_identity_paths_or_a_cache_namespace() {
        let read = json!({"source_kind":"personal", "workspace_id":"1".repeat(32),
            "conversation_id":"2".repeat(32)});
        assert!(serde_json::from_value::<ReadRequest>(read.clone()).is_ok());
        for field in [
            "owner_principal_id",
            "source_namespace",
            "profile",
            "path",
            "account_id",
        ] {
            let mut wrong = read.clone();
            wrong[field] = json!("forged");
            assert!(
                serde_json::from_value::<ReadRequest>(wrong).is_err(),
                "{field}"
            );
        }
        let mut write = read.clone();
        write["expected_binding"] = json!("3".repeat(64));
        write["messages"] = json!([]);
        write["display_title"] = json!("Public");
        write["conversation_kind"] = json!("public_room");
        assert!(serde_json::from_value::<WriteRequest>(write.clone()).is_ok());
        write["owner_principal_id"] = json!("f".repeat(64));
        assert!(serde_json::from_value::<WriteRequest>(write).is_err());
    }
}
