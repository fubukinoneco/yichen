use super::*;
use yichen_remote_client::{ForumPosts, ForumRead, ForumReplyCreated, ForumThreadCreated, ForumThreads};

pub(super) fn assert_round_trip(client: &client::OwnedClient, workspace: &str, member: &str,
    published: &forum::PublishedForum, observer: &mut postgres::Client, stages: &mut Stages) {
    let scope = client.selected(workspace);
    let create = ForumMutation::CreateThread { mutation_id: ipc::random_hex(16).unwrap(), board_id: published.board.clone(),
        title: "Synthetic ordinary client topic".into(), body_text: "Synthetic native client forum body".into(), tag_ids: vec![] };
    let first: ForumThreadCreated = serde_json::from_value(client_success(client.client.forum_mutate(&scope,
        create.clone()), "forum_thread_create").data).unwrap();
    let replay: ForumThreadCreated = serde_json::from_value(client_success(client.client.forum_mutate(&scope,
        create), "forum_thread_replay").data).unwrap();
    assert_eq!(first.thread, replay.thread);
    assert_eq!(first.first_post, replay.first_post);
    assert_eq!(first.thread.author_member_id, member);
    assert!(first.first_post.resource_quotes.is_empty());
    let reply_key = ipc::random_hex(16).unwrap();
    let reply = ForumMutation::Reply { mutation_id: reply_key.clone(), thread_id: first.thread.thread_id.clone(),
        parent_post_id: Some(first.first_post.post_id.clone()), quote_post_id: Some(first.first_post.post_id.clone()),
        body_text: "Synthetic ordinary reply with original parent and quote".into() };
    let result: ForumReplyCreated = serde_json::from_value(client_success(client.client.forum_mutate(&scope,
        reply.clone()), "forum_reply_create").data).unwrap();
    let replay: ForumReplyCreated = serde_json::from_value(client_success(client.client.forum_mutate(&scope,
        reply), "forum_reply_replay").data).unwrap();
    assert_eq!(result.post, replay.post);
    assert_eq!(result.post.author_member_id, member);
    let count: i64 = observer.query_one("SELECT count(*) FROM yichen_server.forum_posts WHERE workspace_id=$1 AND thread_id=$2",
        &[&workspace, &first.thread.thread_id]).unwrap().get(0);
    assert_eq!(count, 2);
    assert_eq!(client.client.forum_mutate(&scope, ForumMutation::Reply { mutation_id: reply_key,
        thread_id: first.thread.thread_id.clone(), parent_post_id: Some(first.first_post.post_id.clone()),
        quote_post_id: Some(first.first_post.post_id.clone()), body_text: "Changed original key cannot insert a post".into(),
    }).err().unwrap().code(), "remote.idempotency_conflict");
    let after: i64 = observer.query_one("SELECT count(*) FROM yichen_server.forum_posts WHERE workspace_id=$1 AND thread_id=$2",
        &[&workspace, &first.thread.thread_id]).unwrap().get(0);
    assert_eq!(after, count);
    let posts: ForumPosts = serde_json::from_value(client_success(client.client.forum_read(&scope,
        ForumRead::Posts { thread_id: first.thread.thread_id.clone(), cursor: None }), "forum_posts_after_write")).unwrap();
    assert_eq!(posts.posts, vec![first.first_post.clone(), result.post.clone()]);
    let topics: ForumThreads = serde_json::from_value(client_success(client.client.forum_read(&scope,
        ForumRead::Threads { board_id: published.board.clone(), cursor: None }), "forum_threads_after_write")).unwrap();
    assert!(topics.threads.iter().any(|thread| thread.thread_id == first.thread.thread_id));
    let mut wrong = scope.clone(); wrong.source_revision = "0".repeat(32);
    assert_eq!(client.client.forum_mutate(&wrong, ForumMutation::Reply { mutation_id: ipc::random_hex(16).unwrap(),
        thread_id: first.thread.thread_id, parent_post_id: None, quote_post_id: None, body_text: "Wrong source must not write".into(),
    }).err().unwrap().code(), "remote.request_context_changed");
    let after_wrong: i64 = observer.query_one("SELECT count(*) FROM yichen_server.forum_posts WHERE workspace_id=$1 AND thread_id=$2",
        &[&workspace, &result.post.thread_id]).unwrap().get(0);
    assert_eq!(after_wrong, count);
    stages.mark("actual_forum_create_reply_original_replay_and_host_readback");
}
