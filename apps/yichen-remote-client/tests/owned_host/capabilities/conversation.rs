use super::*;
use yichen_contracts::{ServerConversationDirectoryPage, ServerConversationMessagePage,
    ServerConversationMessageSendResult, ServerConversationReadResult, ServerConversationThreadKind,
    ServerConversationThreadPage};
use yichen_remote_client::{ConversationThreadCursor, SourceSelection};

fn read<T: DeserializeOwned>(client: &client::OwnedClient, workspace: &str, input: ConversationRead, field: &str) -> T {
    decode(client_success(client.client.conversation_read(&client.selected(workspace), input), "conversation_read").data, field)
}

fn send(client: &client::OwnedClient, scope: &SourceSelection, input: ConversationMutation) -> ServerConversationMessageSendResult {
    decode(client_success(client.client.conversation_mutate(scope, input), "conversation_send").data, "result")
}

pub(super) fn assert_round_trip(client: &client::OwnedClient, workspace: &str, member: &str,
    observer: &mut postgres::Client, stages: &mut Stages) {
    let scope = client.selected(workspace);
    let directory: ServerConversationDirectoryPage = read(client, workspace,
        ConversationRead::Directory { after_member_id: None }, "directory");
    directory.validate().unwrap();
    assert!(directory.members.iter().any(|entry| entry.member_id == member && entry.is_self));
    let peer = directory.members.iter().find(|entry| !entry.is_self).expect("original native Host owner is a genuine other actor");
    let continued: ServerConversationDirectoryPage = read(client, workspace, ConversationRead::Directory {
        after_member_id: Some(directory.members[0].member_id.clone()) }, "directory");
    assert_eq!(continued.members, directory.members[1..]);
    let initial: ServerConversationThreadPage = read(client, workspace, ConversationRead::Threads { cursor: None }, "thread_page");
    assert!(initial.threads.iter().any(|thread| thread.kind == ServerConversationThreadKind::PublicRoom));
    stages.mark("native_directory_and_original_public_projection_read");

    let first_key = ipc::random_hex(16).unwrap();
    let first_input = ConversationMutation::Send { mutation_id: first_key.clone(), target: ConversationTarget::PublicRoom {},
        reply_to_message_id: None, body_text: "Synthetic original public message one".into() };
    // Deliberately do not publish this actual reply to a view. This is not a simulated lost wire reply.
    let first = send(client, &scope, first_input.clone());
    let second = send(client, &scope, ConversationMutation::Send { mutation_id: ipc::random_hex(16).unwrap(),
        target: ConversationTarget::PublicRoom {}, reply_to_message_id: Some(first.message.message_id.clone()),
        body_text: "Independent second message while the first view result is unconfirmed".into() });
    assert!(second.message.thread_sequence > first.message.thread_sequence);
    let replay = send(client, &scope, first_input.clone());
    assert_eq!(replay, first, "the exact original key/payload returns the original transaction result after a later send");
    assert_eq!(message_count(observer, workspace), 2);
    let changed = ConversationMutation::Send { mutation_id: first_key, target: ConversationTarget::PublicRoom {},
        reply_to_message_id: None, body_text: "Same key with changed body must not create a message".into() };
    assert_eq!(client.client.conversation_mutate(&scope, changed).err().unwrap().code(), "remote.idempotency_conflict");
    assert_eq!(message_count(observer, workspace), 2, "original Host fingerprint mismatch cannot produce a second effect");

    let page: ServerConversationMessagePage = read(client, workspace, ConversationRead::Messages {
        thread_id: first.thread.thread_id.clone(), before_thread_sequence: None }, "message_page");
    assert_eq!(page.messages, vec![first.message.clone(), second.message.clone()]);
    let older: ServerConversationMessagePage = read(client, workspace, ConversationRead::Messages {
        thread_id: first.thread.thread_id.clone(), before_thread_sequence: Some(second.message.thread_sequence) }, "message_page");
    assert_eq!(older.messages, vec![first.message.clone()]);
    assert!(older.next_before_thread_sequence.is_none());
    let unread: ServerConversationThreadPage = read(client, workspace, ConversationRead::Threads { cursor: None }, "thread_page");
    assert!(unread.threads.iter().find(|thread| thread.thread_id == first.thread.thread_id).unwrap().unread_count > 0);
    let read_input = ConversationMutation::Read { mutation_id: ipc::random_hex(16).unwrap(),
        thread_id: first.thread.thread_id.clone(), last_read_thread_sequence: second.message.thread_sequence };
    let read_result: ServerConversationReadResult = decode(client_success(client.client.conversation_mutate(&scope,
        read_input.clone()), "conversation_mark_read").data, "result");
    let read_replay: ServerConversationReadResult = decode(client_success(client.client.conversation_mutate(&scope,
        read_input), "conversation_read_replay").data, "result");
    assert_eq!(read_replay, read_result);
    let cursor: i64 = observer.query_one("SELECT last_read_thread_sequence FROM yichen_server.conversation_read_cursors WHERE workspace_id=$1 AND member_id=$2 AND thread_id=$3",
        &[&workspace, &member, &first.thread.thread_id]).unwrap().get(0);
    assert_eq!(cursor as u64, second.message.thread_sequence);
    let read_threads: ServerConversationThreadPage = read(client, workspace, ConversationRead::Threads { cursor: None }, "thread_page");
    assert_eq!(read_threads.threads.iter().find(|thread| thread.thread_id == first.thread.thread_id).unwrap().unread_count, 0);
    stages.mark("original_send_replay_history_cursor_and_read_transaction_verified");

    let direct = send(client, &scope, ConversationMutation::Send { mutation_id: ipc::random_hex(16).unwrap(),
        target: ConversationTarget::DirectMember { member_id: peer.member_id.clone() }, reply_to_message_id: None,
        body_text: "Synthetic direct message to the original native owner actor".into() });
    assert_eq!(direct.thread.kind, ServerConversationThreadKind::Direct);
    assert_eq!(direct.thread.peer_member_id.as_deref(), Some(peer.member_id.as_str()));
    let direct_history: ServerConversationMessagePage = read(client, workspace, ConversationRead::Messages {
        thread_id: direct.thread.thread_id.clone(), before_thread_sequence: None }, "message_page");
    assert_eq!(direct_history.messages, vec![direct.message.clone()]);
    let threads: ServerConversationThreadPage = read(client, workspace, ConversationRead::Threads { cursor: None }, "thread_page");
    let last: ServerConversationThreadPage = read(client, workspace, ConversationRead::Threads {
        cursor: Some(ConversationThreadCursor { snapshot_workspace_event_sequence: threads.snapshot_workspace_event_sequence,
            before_workspace_event_sequence: direct.thread.latest_workspace_event_sequence,
            before_thread_id: direct.thread.thread_id.clone() }) }, "thread_page");
    assert!(last.threads.iter().all(|thread| thread.thread_id != direct.thread.thread_id));
    assert!(last.threads.iter().any(|thread| thread.thread_id == first.thread.thread_id));
    let mut wrong = scope.clone(); wrong.workspace_id = "0".repeat(32);
    let count = message_count(observer, workspace);
    assert_eq!(client.client.conversation_mutate(&wrong, ConversationMutation::Send { mutation_id: ipc::random_hex(16).unwrap(),
        target: ConversationTarget::PublicRoom {}, reply_to_message_id: None, body_text: "Wrong selected workspace cannot create this message".into(),
    }).err().unwrap().code(), "remote.request_context_changed");
    assert_eq!(message_count(observer, workspace), count);
    stages.mark("actual_direct_history_pagination_and_wrong_source_zero_effect");
}
