use super::*;
use serde::de::DeserializeOwned;
use yichen_contracts::{ServerConversationDirectoryRequest, ServerConversationMessageSendRequest,
    ServerConversationMessageTarget, ServerConversationMessagesRequest, ServerConversationReadRequest,
    ServerConversationSessionRequest, ServerConversationThreadListRequest, ServerForumReplyCreateRequest,
    ServerForumSessionRequest, ServerForumThreadCreateRequest};
use yichen_remote_client::{ConversationMutation, ConversationRead, ConversationTarget, ForumMutation};

mod conversation { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../yichen-remote-client/tests/owned_host/capabilities/conversation.rs")); }
mod forum_write { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../yichen-remote-client/tests/owned_host/capabilities/forum_write.rs")); }

fn decode<T: DeserializeOwned>(value: Value, field: &str) -> T {
    serde_json::from_value(value.get(field).cloned().expect("original bounded result field")).unwrap()
}

fn message_count(observer: &mut postgres::Client, workspace: &str) -> i64 {
    observer.query_one("SELECT count(*) FROM yichen_server.conversation_messages WHERE workspace_id=$1",
        &[&workspace]).unwrap().get(0)
}

#[test]
fn static_conversation_forum_arguments_match_original_dto_before_native_bootstrap() {
    let session = ServerConversationSessionRequest { workspace_id: "1".repeat(32), session_id: "2".repeat(32),
        member_id: "3".repeat(32), session_policy_generation: 1 };
    let now = 1_800_000_000_000;
    ServerConversationDirectoryRequest { session: session.clone(), after_member_id: None, limit: 100, now_unix_ms: now }.validate().unwrap();
    ServerConversationThreadListRequest { session: session.clone(), snapshot_workspace_event_sequence: None,
        before_workspace_event_sequence: None, before_thread_id: None, limit: 50, now_unix_ms: now }.validate().unwrap();
    ServerConversationMessagesRequest { session: session.clone(), thread_id: "4".repeat(32),
        before_thread_sequence: Some(2), limit: 50, now_unix_ms: now }.validate().unwrap();
    for target in [ServerConversationMessageTarget::PublicRoom, ServerConversationMessageTarget::DirectMember { member_id: "5".repeat(32) }] {
        ServerConversationMessageSendRequest { session: session.clone(), mutation_id: "6".repeat(32), target,
            reply_to_message_id: None, body_text: "Synthetic original contract preflight".into(), created_at_unix_ms: now }.validate().unwrap();
    }
    ServerConversationReadRequest { session, mutation_id: "7".repeat(32), thread_id: "4".repeat(32),
        last_read_thread_sequence: 2, updated_at_unix_ms: now }.validate().unwrap();
    let session = ServerForumSessionRequest { workspace_id: "1".repeat(32), session_id: "2".repeat(32),
        member_id: "3".repeat(32), session_policy_generation: 1 };
    ServerForumThreadCreateRequest { session: session.clone(), board_id: "4".repeat(32), title: "Synthetic ordinary topic".into(),
        body_text: "Synthetic ordinary forum body".into(), tag_ids: vec![], resource_quotes: vec![], created_at_unix_ms: now }.validate().unwrap();
    ServerForumReplyCreateRequest { session, thread_id: "5".repeat(32), parent_post_id: Some("6".repeat(32)),
        quote_post_id: Some("6".repeat(32)), body_text: "Synthetic reply".into(), resource_quotes: vec![], created_at_unix_ms: now }.validate().unwrap();
    for value in [json!({"kind":"directory","after_member_id":null}), json!({"kind":"threads","cursor":null}),
        json!({"kind":"messages","thread_id":"4".repeat(32),"before_thread_sequence":null})] {
        serde_json::from_value::<ConversationRead>(value).unwrap();
    }
    serde_json::from_value::<ConversationMutation>(json!({"kind":"send","mutation_id":"6".repeat(32),
        "target":{"kind":"public_room"},"reply_to_message_id":null,"body_text":"Synthetic"})).unwrap();
    assert!(serde_json::from_value::<ConversationMutation>(json!({"kind":"send","mutation_id":"6".repeat(32),
        "target":{"kind":"public_room","owner":true},"reply_to_message_id":null,"body_text":"Synthetic"})).is_err());
    for value in [json!({"kind":"create_thread","mutation_id":"7".repeat(32),"board_id":"4".repeat(32),
        "title":"Synthetic ordinary topic","body_text":"Synthetic","tag_ids":[]}),
        json!({"kind":"reply","mutation_id":"8".repeat(32),"thread_id":"5".repeat(32),
            "parent_post_id":null,"quote_post_id":null,"body_text":"Synthetic"})] {
        serde_json::from_value::<ForumMutation>(value).unwrap();
    }
}

#[test]
#[ignore = "owned synthetic Wry Host, PostgreSQL and pinned loopback; no client windows, provider or system credentials"]
fn real_thin_conversation_and_forum_use_original_host_idempotent_mutations() {
    static_conversation_forum_arguments_match_original_dto_before_native_bootstrap();
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let approved = workspace.join(".validation/remote-client-conversation-20261008");
    fs::create_dir_all(&approved).unwrap();
    let root = approved.join(format!("host-{}", ipc::random_hex(16).unwrap()));
    fs::create_dir(&root).unwrap();
    assert_eq!(root.canonicalize().unwrap().parent(), Some(approved.canonicalize().unwrap().as_path()));
    let runtime = workspace.join("var/vendor/postgresql-17.10-windows-x86_64").canonicalize().unwrap();
    let mut stages = Stages::new(&root);
    stages.mark("capability_bootstrap_started");
    let mut host = NativeApp::new(&root.join("host-data"), &runtime, "dialogue-host", "c");
    let mut issuer = NativeApp::new(&root.join("issuer-data"), &runtime, "dialogue-issuer", "d");
    let (initialized, context) = start_host(&host, &root);
    let published = forum::publish(&host, &initialized);
    let inputs = RegistrationInputs::new();
    let (known, _, _) = super::super::bootstrap::join_with_page(&host, &issuer, &initialized, &context, &inputs);
    let member = known.member_card.as_ref().unwrap().claims.member_id.clone();
    let target = initialized.workspace.workspace_id.clone();
    let invitation = yichen_interconnect::encode_invitation_code(&WorkspaceInvitation::Server { server_license: initialized.license.clone() }).unwrap();
    let identity = issuer.app.state::<DesktopIdentityState>().with_current_interconnect_material(&issuer.scope,
        |identity, _, _| Ok(identity.identity().clone())).unwrap();
    let mut client = client::OwnedClient::import(&root.join("client"),
        &issuer.scope.profile.paths().identity_directory().join("formal.yid"), "dialogue-issuer",
        "dialogue-issuer isolated formal identity passphrase", &identity);
    assert_eq!(client.login(&invitation, inputs.password_authentication()), target);
    assert!(client.client.snapshot().unwrap().sources[0].conversation_available);
    let mut observer = host.app.state::<DesktopPostgresState>()
        .connect_primary_server_database(&host.app.state::<DesktopIdentityState>()).unwrap();
    actual_session(&mut observer, &target, &member, &client);
    stages.mark("actual_native_client_original_module_session_ready");
    conversation::assert_round_trip(&client, &target, &member, &mut observer, &mut stages);
    forum_write::assert_round_trip(&client, &target, &member, &published, &mut observer, &mut stages);
    let before = message_count(&mut observer, &target);
    let original_scope = client.selected(&target);
    client.client.disconnect(&original_scope).unwrap();
    assert_eq!(client.client.conversation_mutate(&original_scope, ConversationMutation::Send {
        mutation_id: ipc::random_hex(16).unwrap(), target: ConversationTarget::PublicRoom {},
        reply_to_message_id: None, body_text: "Retired source must never send".into(),
    }).err().unwrap().code(), "remote.request_context_changed");
    assert_eq!(message_count(&mut observer, &target), before);
    stages.mark("retired_source_rejected_before_mutation_no_view_owner_authority");
    client.finish(); drop(observer); issuer.finish(); drop(context); host.finish();
    stages.mark("all_capability_owned_resources_returned");
    fs::write(root.join("result.json"), serde_json::to_vec_pretty(&json!({"passed":true,"provider_calls":0,
        "client_windows":0,"secret_backend":"injected_store","host_wry":true,"mac_linux_gate":false,
        "conversation_directory_history_send_read":true,"exact_original_mutation_replay":true,
        "reply_discard_is_not_network_fault_injection":true,"forum_create_reply":true,"management_exposed":false})).unwrap()).unwrap();
    println!("thin conversation/forum Host evidence retained: {}", root.display());
}
