use super::*;
use yichen_contracts::{ServerForumAdminActor, ServerForumBoardCreateRequest, ServerForumSessionRequest,
    ServerForumSettingsChangeRequest, ServerForumThreadCreateRequest};
use yichen_remote_client::{ForumBoards, ForumPosts, ForumRead, ForumThreads};

pub(super) struct PublishedForum { pub board: String, pub thread: String, pub body: String }

pub(super) fn publish(host: &NativeApp, initialized: &ServerInitializationResult) -> PublishedForum {
    let identity = host.app.state::<DesktopIdentityState>();
    let postgres = host.app.state::<DesktopPostgresState>();
    let (old_session, _) = postgres.establish_cached_local_owner_session(&identity,
        postgres.connect_primary_server_database(&identity).unwrap(), &initialized.license, ipc::unix_time_ms().unwrap()).unwrap();
    let forum = PostgresForumStore::new(postgres.connect_primary_server_database(&identity).unwrap());
    let actor = ServerForumAdminActor { workspace_id: initialized.workspace.workspace_id.clone(),
        actor_person_id: host.scope.native.owner_person_id.clone(), actor_device_id: host.scope.native.device_id.clone(),
        updated_at_unix_ms: ipc::unix_time_ms().unwrap() };
    forum.set_enabled_and_content_access(&ServerForumSettingsChangeRequest { actor: actor.clone(), enabled: true },
        None, Some(&[SERVER_ROLE_MEMBER_ID.to_owned()])).expect("actual local owner publishes only the forum projection");
    let board = forum.create_board(&ServerForumBoardCreateRequest { actor, display_name: "Synthetic shared board".into(),
        description: "Owned first-slice forum evidence".into(), sort_order: 1 }).unwrap();
    // Publishing changes policy; use the original local owner's normal stale-session retirement.
    postgres.invalidate_local_owner_session(&old_session.session_id);
    let (session, _) = postgres.establish_cached_local_owner_session(&identity,
        postgres.connect_primary_server_database(&identity).unwrap(), &initialized.license, ipc::unix_time_ms().unwrap()).unwrap();
    let body = "Synthetic Host forum material: same server account, distinct native devices.".to_owned();
    let (thread, post) = forum.create_thread(&ServerForumThreadCreateRequest {
        session: ServerForumSessionRequest { workspace_id: session.workspace_id, session_id: session.session_id,
            member_id: session.member_id, session_policy_generation: session.policy_generation },
        board_id: board.board_id.clone(), title: "Shared client proof".into(), body_text: body.clone(),
        tag_ids: vec![], resource_quotes: vec![], created_at_unix_ms: ipc::unix_time_ms().unwrap(),
    }).expect("original forum owner persists synthetic content, not a projected mock");
    assert_eq!(post.body_text, body);
    PublishedForum { board: board.board_id, thread: thread.thread_id, body }
}

pub(super) fn assert_reads(client: &client::OwnedClient, workspace: &str, published: &PublishedForum) {
    let selected = client.selected(workspace);
    let boards: ForumBoards = serde_json::from_value(client_success(client.client.forum_read(&selected, ForumRead::Boards {}), "forum_boards")).unwrap();
    assert!(boards.boards.iter().any(|board| board.board_id == published.board));
    let threads: ForumThreads = serde_json::from_value(client_success(client.client.forum_read(&selected,
        ForumRead::Threads { board_id: published.board.clone(), cursor: None }), "forum_threads")).unwrap();
    assert!(threads.threads.iter().any(|thread| thread.thread_id == published.thread));
    assert!(!threads.has_more_threads);
    let posts: ForumPosts = serde_json::from_value(client_success(client.client.forum_read(&selected,
        ForumRead::Posts { thread_id: published.thread.clone(), cursor: None }), "forum_posts")).unwrap();
    assert_eq!(posts.thread.thread_id, published.thread);
    assert_eq!(posts.posts.len(), 1);
    assert_eq!(posts.posts[0].body_text, published.body);
    assert!(!posts.has_more_posts);
}
