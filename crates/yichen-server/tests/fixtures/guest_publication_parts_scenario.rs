//! Real Guest publication/history transactions; image transfer commit is synthetic.
use super::*;

fn make_part(
    session_actor: (&str, &str),
    thread: &str,
    publication_id: &str,
    id: u64,
    content: ConversationContentV1,
) -> ConversationGuestMediaPublishRequestV1 {
    ConversationGuestMediaPublishRequestV1 {
        version: 1,
        mutation_id: key(id),
        source_workspace_id: session_actor.0.into(),
        actor_id: session_actor.1.into(),
        conversation_id: thread.into(),
        publication_id: publication_id.into(),
        text: content.legacy_body(),
        content,
    }
}

fn publish_part(
    store: &PostgresConversationStore,
    guest: &ServerConversationSessionRequest,
    request: &ConversationGuestMediaPublishRequestV1,
) -> Result<
    (
        ServerConversationGuestAiPublishResult,
        IdempotencyResultOrigin,
    ),
    yichen_server::ServerConversationError,
> {
    store.publish_guest_media_idempotent(
        guest,
        request,
        NOW + 1000,
        &grant(
            CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION,
            &request.mutation_id,
            request,
        ),
        NOW + 86_400_000,
    )
}

pub(super) fn run(
    store: &PostgresConversationStore,
    cold: &PostgresConversationStore,
    owner: &ServerConversationSessionRequest,
    a: &ServerConversationSessionRequest,
    b: &ServerConversationSessionRequest,
    source: &str,
    [actor_a, actor_b]: [&str; 2],
    direct: &str,
    server_id: &str,
) {
    let history = |read_store: &PostgresConversationStore, thread: &str, limit: u32| {
        read_store
            .content_messages_with_parts(&ServerConversationMessagesRequest {
                session: owner.clone(),
                thread_id: thread.into(),
                before_thread_sequence: None,
                limit,
                now_unix_ms: NOW + 1000,
            })
            .unwrap()
    };
    let text_part = |actor: &str, thread: &str, batch: &str, id: u64, text: &str| {
        make_part(
            (source, actor),
            thread,
            batch,
            id,
            ConversationContentV1::from_legacy_text(&key(id), text),
        )
    };
    let receipt =
        |request: &ConversationGuestMediaPublishRequestV1| ConversationGuestMediaReceiptRequestV1 {
            version: 1,
            source_workspace_id: source.into(),
            actor_id: request.actor_id.clone(),
            conversation_id: request.conversation_id.clone(),
            publication_id: request.publication_id.clone(),
            content_sha256: request.content.fingerprint().unwrap(),
        };
    let batch_key = "0123456789abcdef0123456789abcdef";
    let first = text_part(
        actor_a,
        direct,
        &format!("ycp1:{batch_key}:3:0"),
        9_100,
        "first\n",
    );
    let media_ref = ConversationMediaRefV1 {
        version: 1,
        media_id: key(9_101),
        sha256: "5".repeat(64),
        byte_length: 67,
        mime_type: "image/png".into(),
        width: 1,
        height: 1,
        animated: false,
    };
    let image = make_part(
        (source, actor_a),
        direct,
        &format!("ycp1:{batch_key}:3:1"),
        9_101,
        ConversationContentV1 {
            version: 1,
            parts: vec![ConversationContentPartV1::Attachment {
                part_id: "middle-image".into(),
                attachment: ConversationContentAttachmentV1 {
                    media_ref: media_ref.clone(),
                    display_name: "middle.png".into(),
                    metadata: ConversationAttachmentMetadataV1::default(),
                },
            }],
        },
    );
    let last = text_part(
        actor_a,
        direct,
        &format!("ycp1:{batch_key}:3:2"),
        9_102,
        "\nlast",
    );
    let first_result = publish_part(store, a, &first).unwrap().0;
    let upload = |id: &str| {
        let binding = ConversationMediaTransferBindingV1::Upload {
            binding: ConversationMediaUploadBindingV1 {
                version: 1,
                scope: PdiRelayScopeV1::Server {
                    server_id: server_id.into(),
                    workspace_id: a.workspace_id.clone(),
                },
                conversation_id: direct.into(),
                publication: ConversationMediaPublicationV1::GuestReply {
                    source_workspace_id: source.into(),
                    actor_id: actor_a.into(),
                    publication_id: id.into(),
                },
                media_ref: media_ref.clone(),
            },
        };
        store
            .authorize_server_media(a, &binding, NOW + 1000)
            .unwrap()
    };
    let wrong_pin = upload("old-response:part:1");
    guest_media_scenario::register_snapshot(store, &wrong_pin, a, &"6".repeat(32), 9_103);
    assert_eq!(
        publish_part(store, a, &image).unwrap_err().kind(),
        ServerConversationErrorKind::AccessDenied
    );
    let wire_pin = upload(&image.publication_id);
    guest_media_scenario::register_snapshot(store, &wire_pin, a, &"6".repeat(32), 9_104);
    let image_result = publish_part(store, a, &image).unwrap().0;
    let (before, parts) = history(cold, direct, 100);
    assert!(
        !parts.contains_key(&first_result.message_id)
            && !parts.contains_key(&image_result.message_id)
    );
    assert_eq!(
        cold.guest_media_publication_receipt(a, &receipt(&first), NOW + 1000)
            .unwrap(),
        Some(first_result.clone())
    );
    assert_eq!(
        cold.guest_media_publication_receipt(a, &receipt(&last), NOW + 1000)
            .unwrap(),
        None
    );
    assert_eq!(
        history(cold, direct, 100).0,
        before,
        "missing final receipt must not publish"
    );
    let last_result = publish_part(store, a, &last).unwrap().0;
    let (after, complete) = history(cold, direct, 100);
    let mut group_key = None;
    for (ordinal, (request, result)) in [&first, &image, &last]
        .into_iter()
        .zip([&first_result, &image_result, &last_result])
        .enumerate()
    {
        let part = &complete[&result.message_id];
        assert_eq!(part.response_ordinal, ordinal as u16);
        assert_eq!(part.response_segment_count, 3);
        assert_eq!(part.response_delivery_status, "delivered");
        assert_ne!(part.response_id, batch_key);
        assert_eq!(
            group_key
                .get_or_insert_with(|| part.response_id.clone())
                .as_str(),
            part.response_id.as_str()
        );
        let saved = after
            .messages
            .iter()
            .find(|row| row.message.message_id == result.message_id)
            .unwrap();
        assert_eq!(saved.content, request.content);
        assert_eq!(
            cold.guest_media_publication_receipt(a, &receipt(request), NOW + 1000)
                .unwrap(),
            Some(result.clone())
        );
    }
    let (_, tail) = history(cold, direct, 1);
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[&last_result.message_id].response_ordinal, 2);
    assert_eq!(
        publish_part(store, a, &last).unwrap(),
        (last_result.clone(), IdempotencyResultOrigin::Reused)
    );
    assert_eq!(
        publish_part(
            store,
            a,
            &ConversationGuestMediaPublishRequestV1 {
                mutation_id: key(9_105),
                ..last.clone()
            }
        )
        .unwrap()
        .0,
        last_result
    );
    assert_eq!(history(cold, direct, 100), (after, complete));

    let mut member_ids = vec![actor_a.into(), actor_b.into()];
    member_ids.sort();
    let create = ServerConversationGroupCreateRequest {
        session: owner.clone(),
        mutation_id: key(9_106),
        display_name: "Guest publication parts".into(),
        member_ids,
        created_at_unix_ms: NOW + 1000,
    };
    let group = store
        .create_group_idempotent(
            &create,
            &grant("group", &create.mutation_id, &create),
            NOW + 86_400_000,
        )
        .unwrap()
        .0
        .thread_id;
    let target = ServerConversationMessageTarget::Group {
        thread_id: group.clone(),
    };
    let prompt = send(
        store,
        owner,
        target.clone(),
        "Registered group prompt",
        9_107,
    );
    for (session, actor, start) in [(a, actor_a, 9_110), (b, actor_b, 9_160)] {
        for attempt in 0..40 {
            let deliveries = pull(store, session, source).deliveries;
            let seen = deliveries
                .iter()
                .any(|item| item.message.message_id == prompt.message.message_id);
            let last = deliveries
                .last()
                .expect("guest receives the original group prompt");
            ack(
                store,
                session,
                source,
                actor,
                last.message.workspace_event_sequence,
                start + attempt,
            );
            if seen {
                break;
            }
            assert!(
                attempt < 39,
                "bounded test ingress did not reach the group prompt"
            );
        }
    }

    let mixed_key = "22222222222222222222222222222222";
    let first = text_part(
        actor_a,
        &group,
        &format!("ycp1:{mixed_key}:2:0"),
        9_210,
        "actor A first",
    );
    let first_a = publish_part(store, a, &first).unwrap().0;
    let other = text_part(
        actor_b,
        &group,
        &format!("ycp1:{mixed_key}:2:1"),
        9_211,
        "actor B final",
    );
    let final_b = publish_part(store, b, &other).unwrap().0;
    let mismatched = text_part(
        actor_a,
        &group,
        &format!("ycp1:{mixed_key}:3:2"),
        9_212,
        "different count",
    );
    let mismatched = publish_part(store, a, &mismatched).unwrap().0;
    assert!(
        history(cold, &group, 100).1.is_empty(),
        "different actor or count cannot fill a missing receipt"
    );
    send(
        store,
        owner,
        target,
        "Independent interleaved message",
        9_213,
    );
    let last = text_part(
        actor_a,
        &group,
        &format!("ycp1:{mixed_key}:2:1"),
        9_214,
        "actor A final",
    );
    let last_a = publish_part(store, a, &last).unwrap().0;
    let (_, grouped) = history(cold, &group, 100);
    assert_eq!(grouped.len(), 2);
    assert_eq!(
        grouped[&first_a.message_id].response_id,
        grouped[&last_a.message_id].response_id
    );
    assert!(
        !grouped.contains_key(&final_b.message_id) && !grouped.contains_key(&mismatched.message_id)
    );

    for (ordinal, thread, id) in [(0, direct, 9_215), (1, group.as_str(), 9_216)] {
        let part = text_part(
            actor_a,
            thread,
            &format!("ycp1:{}:2:{ordinal}", "3".repeat(32)),
            id,
            "different threads",
        );
        let result = publish_part(store, a, &part).unwrap().0;
        assert!(
            !history(cold, thread, 100)
                .1
                .contains_key(&result.message_id)
        );
    }
    for ordinal in [1, 0] {
        let part = text_part(
            actor_a,
            &group,
            &format!("ycp1:{}:2:{ordinal}", "4".repeat(32)),
            9_217 + ordinal,
            "reversed ordinals",
        );
        publish_part(store, a, &part).unwrap();
    }
    assert_eq!(
        history(cold, &group, 100).1,
        grouped,
        "out-of-order and cross-thread parts remain flat"
    );
    eprintln!("guest publication parts: direct=3, group=2, partial/replay/cross-scope held");
}
