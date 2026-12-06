use std::{panic::AssertUnwindSafe, path::Path};

use postgres::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    IdempotencyContext, ServerConversationMessagePage, ServerConversationMessagesRequest,
    ServerConversationSessionRequest, ServerConversationThreadMembersRequest,
    WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresDatabaseCatalog, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_server::PostgresConversationStore;

pub const WORKSPACE: &str = "11111111111111111111111111111111";
pub const SERVER: &str = "22222222222222222222222222222222";
pub const OWNER_PERSON: &str = "3333333333333333333333333333333333333333333333333333333333333333";
pub const OWNER_DEVICE: &str = "44444444444444444444444444444444";
pub const OTHER_MEMBER: &str = "55555555555555555555555555555555";
pub const BASELINE_FILE: &str = "v35-baseline.json";
pub const REPLAY_EXPIRY: u64 = 100_000;

#[derive(Serialize, Deserialize)]
pub struct Scope {
    pub owner: ServerConversationSessionRequest,
    pub other: ServerConversationSessionRequest,
    pub ai_actor_id: String,
    pub direct_thread: String,
    pub group_thread: String,
    pub file_message: String,
}

pub type Ledger = Vec<(u32, String, String)>;

#[derive(Serialize, Deserialize)]
pub struct Baseline {
    pub scope: Scope,
    pub old_ledger: Ledger,
    pub durable_rows: Value,
    pub owner_read: Value,
}

pub fn frozen_checksums() -> Vec<(u32, String)> {
    serde_json::from_str(include_str!("../p17_yichen_server_checksums.json")).unwrap()
}

pub fn key() -> WorkspaceDatabaseKey {
    WorkspaceDatabaseKey::new(WORKSPACE).unwrap()
}

pub fn credential() -> BootstrapCredential {
    BootstrapCredential::from_secret("c".repeat(64)).unwrap()
}

pub fn id(n: u64) -> String {
    format!("{n:032x}")
}

pub fn grant(action: &str, mutation: &str, request: &impl Serialize) -> IdempotencyContext {
    let encoded = serde_json::to_vec(&json!({"action": action, "arguments": request})).unwrap();
    IdempotencyContext::new(
        mutation,
        format!("{:x}", Sha256::digest(encoded)),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .unwrap()
}

pub fn with_running_cluster<T>(
    runtime: &Path,
    cluster: &Path,
    run: impl FnOnce(&PostgresDatabaseCatalog<'_>) -> T,
) -> T {
    let mut manager = PostgresProcessManager::new(runtime, cluster, credential()).unwrap();
    eprintln!(
        "owned PG start: {cluster:?}, {:?}",
        manager.start().unwrap()
    );
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        run(&manager.database_catalog().unwrap())
    }));
    manager
        .stop(yichen_runtime::StopReason::ApplicationShutdown)
        .expect("stop owned fixture PostgreSQL");
    assert!(!manager.owned_process_is_running().unwrap());
    eprintln!("owned PG stopped: {cluster:?}");
    match result {
        Ok(value) => value,
        Err(error) => std::panic::resume_unwind(error),
    }
}

pub fn ledger(client: &mut Client) -> Ledger {
    client
        .query(
            "SELECT version, checksum::text, applied_at::text FROM yichen_runtime.schema_migrations
         WHERE module_name='yichen.server' ORDER BY version",
            &[],
        )
        .unwrap()
        .into_iter()
        .map(|row| {
            (
                u32::try_from(row.get::<_, i32>(0)).unwrap(),
                row.get(1),
                row.get(2),
            )
        })
        .collect()
}

pub fn durable_rows(client: &mut Client, scope: &Scope) -> Value {
    // Ignore only the column added by v36. Read back durable relationships, not counts.
    let rows: String = client.query_one(
        "SELECT jsonb_build_object(
            'workspace', (SELECT to_jsonb(w) FROM yichen_server.workspaces w WHERE workspace_id=$1),
            'owner', (SELECT to_jsonb(o) FROM yichen_server.owners o WHERE workspace_id=$1),
            'members', (SELECT jsonb_agg(to_jsonb(m) ORDER BY member_id)
                FROM yichen_server.members m WHERE workspace_id=$1),
            'devices', (SELECT jsonb_agg(to_jsonb(d) ORDER BY member_id,device_id)
                FROM yichen_server.member_devices d WHERE workspace_id=$1),
            'roles', (SELECT jsonb_agg(to_jsonb(r) ORDER BY role_id)
                FROM yichen_server.server_roles r WHERE workspace_id=$1),
            'threads', (SELECT jsonb_agg(to_jsonb(t)-'is_default_direct_pair' ORDER BY thread_id)
                FROM yichen_server.conversation_threads t WHERE workspace_id=$1 AND thread_id IN ($2,$3)),
            'group', (SELECT to_jsonb(g) FROM yichen_server.conversation_groups g
                WHERE workspace_id=$1 AND thread_id=$3),
            'group_members', (SELECT jsonb_agg(to_jsonb(m) ORDER BY actor_id)
                FROM yichen_server.conversation_group_members m WHERE workspace_id=$1 AND thread_id=$3),
            'messages', (SELECT jsonb_agg(to_jsonb(m) ORDER BY thread_id,thread_sequence)
                FROM yichen_server.conversation_messages m WHERE workspace_id=$1 AND thread_id IN ($2,$3)),
            'files', (SELECT jsonb_agg(to_jsonb(f) ORDER BY ordinal)
                FROM yichen_server.conversation_message_files f WHERE workspace_id=$1 AND message_id=$4),
            'file_pins', (SELECT jsonb_agg(to_jsonb(p) ORDER BY media_id)
                FROM yichen_server.conversation_message_media p WHERE workspace_id=$1 AND message_id=$4),
            'upload', (SELECT jsonb_agg(to_jsonb(u) ORDER BY media_id)
                FROM yichen_server.conversation_media_uploads u WHERE workspace_id=$1 AND thread_id=$3)
        )::text",
        &[&WORKSPACE, &scope.direct_thread, &scope.group_thread, &scope.file_message],
    ).unwrap().get(0);
    serde_json::from_str(&rows).unwrap()
}

pub fn history(
    store: &PostgresConversationStore,
    session: &ServerConversationSessionRequest,
    thread: &str,
) -> ServerConversationMessagePage {
    store
        .messages(&ServerConversationMessagesRequest {
            session: session.clone(),
            thread_id: thread.into(),
            before_thread_sequence: None,
            limit: 10,
            now_unix_ms: 100,
        })
        .unwrap()
}

pub fn owner_read(catalog: &PostgresDatabaseCatalog<'_>, scope: &Scope) -> Value {
    let store = PostgresConversationStore::new(
        catalog.connect(&DatabaseTarget::workspace(&key())).unwrap(),
    );
    json!({
        "direct": history(&store, &scope.owner, &scope.direct_thread),
        "group": history(&store, &scope.owner, &scope.group_thread),
        "group_members": store.thread_members(&ServerConversationThreadMembersRequest {
            session: scope.owner.clone(), thread_id: scope.group_thread.clone(),
            after_member_id: None, limit: 10, now_unix_ms: 100,
        }).unwrap(),
        "file_metadata": store.file_metadata(
            &scope.owner, &scope.group_thread, std::slice::from_ref(&scope.file_message), 100,
        ).unwrap(),
    })
}
