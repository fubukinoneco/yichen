//! Real PostgreSQL authority/pin/receipt tests. Synthetic transfer receipts do
//! not claim actual image bytes, H2 delivery or dual-application evidence.
use super::*;

pub(super) fn run(
    store: &PostgresConversationStore,
    client: &mut postgres::Client,
    owner: &ServerConversationSessionRequest,
    guest: &ServerConversationSessionRequest,
    other: &ServerConversationSessionRequest,
    source: &str,
    actor: &str,
    server: &str,
) {
    let media = ConversationMediaRefV1 {
        version: 1,
        media_id: key(9_000),
        sha256: "1".repeat(64),
        byte_length: 67,
        mime_type: "image/png".into(),
        width: 1,
        height: 1,
        animated: false,
    };
    let content = ConversationContentV1 {
        version: 1,
        parts: vec![
            ConversationContentPartV1::Text {
                part_id: "prefix".into(),
                text: "Guest image ".into(),
            },
            ConversationContentPartV1::Attachment {
                part_id: "image".into(),
                attachment: ConversationContentAttachmentV1 {
                    media_ref: media.clone(),
                    display_name: "synthetic.png".into(),
                    metadata: ConversationAttachmentMetadataV1::default(),
                },
            },
            ConversationContentPartV1::Text {
                part_id: "suffix".into(),
                text: " preserved".into(),
            },
        ],
    };
    let prepared = store
        .prepare_server_content_thread(&ServerConversationContentPrepareRequestV1 {
            version: 1,
            session: owner.clone(),
            mutation_id: key(9_001),
            target: ServerConversationMessageTarget::DirectMember {
                member_id: actor.into(),
            },
            now_unix_ms: NOW + 1000,
        })
        .unwrap();
    let thread = prepared.thread_id.clone();
    let scope = PdiRelayScopeV1::Server {
        server_id: server.into(),
        workspace_id: owner.workspace_id.clone(),
    };
    let upload = |publication| ConversationMediaTransferBindingV1::Upload {
        binding: ConversationMediaUploadBindingV1 {
            version: 1,
            scope: scope.clone(),
            conversation_id: thread.clone(),
            publication,
            media_ref: media.clone(),
        },
    };
    let human_upload = upload(ConversationMediaPublicationV1::Human {
        mutation_id: key(9_002),
    });
    let human_authority = store
        .authorize_server_media(owner, &human_upload, NOW + 1000)
        .unwrap();
    register_snapshot(store, &human_authority, owner, &"1".repeat(32), 9_002);
    let send = ServerConversationContentMessageSendRequestV1 {
        version: 1,
        request: ServerConversationMessageSendRequest {
            session: owner.clone(),
            mutation_id: key(9_002),
            target: ServerConversationMessageTarget::DirectMember {
                member_id: actor.into(),
            },
            reply_to_message_id: None,
            body_text: content.legacy_body(),
            created_at_unix_ms: NOW + 1000,
        },
        content: content.clone(),
    };
    let input = store
        .send_content_idempotent(
            &send,
            &grant("content-send", &send.request.mutation_id, &send),
            NOW + 86_400_000,
        )
        .unwrap()
        .0;
    let batch = pull(store, guest, source);
    let issued = batch
        .deliveries
        .iter()
        .find(|delivery| delivery.message.message_id == input.message.message.message_id)
        .unwrap();
    let read = ConversationGuestMediaSourceRequestV1 {
        version: 1,
        source_workspace_id: source.into(),
        actor_id: actor.into(),
        conversation_id: thread.clone(),
        message_id: issued.message.message_id.clone(),
        workspace_event_sequence: issued.message.workspace_event_sequence,
    };
    assert_eq!(
        store
            .guest_media_event_source(guest, &read, NOW + 1000)
            .unwrap()
            .content,
        content
    );
    let download = ConversationMediaTransferBindingV1::Download {
        binding: ConversationMediaDownloadBindingV1 {
            version: 1,
            scope: scope.clone(),
            conversation_id: thread.clone(),
            message_id: read.message_id.clone(),
            media_ref: media.clone(),
        },
    };
    assert_eq!(
        store
            .authorize_server_media(guest, &download, NOW + 1000)
            .unwrap()
            .actor_id(),
        actor,
        "the Human source is not a participant in its guest AI's private conversation"
    );
    store
        .verify_media_snapshot(
            &store
                .authorize_server_media(guest, &download, NOW + 1000)
                .unwrap(),
        )
        .unwrap();
    for invalid in [
        ConversationGuestMediaSourceRequestV1 {
            source_workspace_id: key(9_003),
            ..read.clone()
        },
        ConversationGuestMediaSourceRequestV1 {
            actor_id: other.member_id.clone(),
            ..read.clone()
        },
        ConversationGuestMediaSourceRequestV1 {
            workspace_event_sequence: read.workspace_event_sequence + 1,
            ..read.clone()
        },
        ConversationGuestMediaSourceRequestV1 {
            message_id: key(9_004),
            ..read.clone()
        },
    ] {
        assert!(
            store
                .guest_media_event_source(guest, &invalid, NOW + 1000)
                .is_err()
        );
    }
    assert!(
        store
            .guest_media_event_source(other, &read, NOW + 1000)
            .is_err()
    );
    assert!(
        store
            .guest_media_event_source(owner, &read, NOW + 1000)
            .is_err(),
        "Host cannot impersonate an external guest"
    );
    let mut wrong_media = download.clone();
    if let ConversationMediaTransferBindingV1::Download { binding } = &mut wrong_media {
        binding.media_ref.sha256 = "2".repeat(64);
    }
    assert!(
        store
            .authorize_server_media(guest, &wrong_media, NOW + 1000)
            .is_err()
    );
    ack(
        store,
        guest,
        source,
        actor,
        read.workspace_event_sequence,
        9_005,
    );
    assert!(
        store
            .guest_media_event_source(guest, &read, NOW + 1000)
            .is_err(),
        "ACK retires original byte-read responsibility"
    );
    assert!(
        store
            .authorize_server_media(guest, &download, NOW + 1000)
            .is_err()
    );

    let request = ConversationGuestMediaPublishRequestV1 {
        version: 1,
        mutation_id: key(9_006),
        source_workspace_id: source.into(),
        actor_id: actor.into(),
        conversation_id: thread.clone(),
        publication_id: "synthetic-guest-content-9006".into(),
        text: content.legacy_body(),
        content: content.clone(),
    };
    let publish = |request: &ConversationGuestMediaPublishRequestV1| {
        store.publish_guest_media_idempotent(
            guest,
            request,
            NOW + 1000,
            &grant("guest-content-publish", &request.mutation_id, request),
            NOW + 86_400_000,
        )
    };
    let receipt_request = ConversationGuestMediaReceiptRequestV1 {
        version: 1,
        source_workspace_id: source.into(),
        actor_id: actor.into(),
        conversation_id: thread.clone(),
        publication_id: request.publication_id.clone(),
        content_sha256: content.fingerprint().unwrap(),
    };
    let before_count: i64 = client
        .query_one(
            "SELECT count(*) FROM yichen_server.conversation_messages",
            &[],
        )
        .unwrap()
        .get(0);
    assert!(
        store
            .guest_media_publication_receipt(guest, &receipt_request, NOW + 1000)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        client
            .query_one(
                "SELECT count(*) FROM yichen_server.conversation_messages",
                &[]
            )
            .unwrap()
            .get::<_, i64>(0),
        before_count,
        "NotFound receipt is read-only and never resends"
    );
    assert_eq!(
        publish(&request).unwrap_err().kind(),
        ServerConversationErrorKind::AccessDenied,
        "Human's upload pin cannot authorize GuestReply publication"
    );
    let guest_upload = upload(ConversationMediaPublicationV1::GuestReply {
        source_workspace_id: source.into(),
        actor_id: actor.into(),
        publication_id: request.publication_id.clone(),
    });
    let guest_authority = store
        .authorize_server_media(guest, &guest_upload, NOW + 1000)
        .unwrap();
    assert_eq!(guest_authority.actor_id(), actor);
    assert!(
        store
            .authorize_server_media(other, &guest_upload, NOW + 1000)
            .is_err()
    );
    assert!(
        store
            .authorize_server_media(owner, &guest_upload, NOW + 1000)
            .is_err()
    );
    register_snapshot(store, &guest_authority, guest, &"6".repeat(32), 9_006);
    // Existing opt-out semantics: accepted output still returns to its source.
    register(
        store,
        guest,
        &ServerConversationGuestAiRegisterRequest {
            mutation_id: key(9_007),
            source_workspace_id: source.into(),
            display_name: "Guest A AI".into(),
            avatar_data_url: None,
            enabled: false,
        },
    );
    store
        .authorize_server_media(guest, &guest_upload, NOW + 1000)
        .unwrap();
    let published = publish(&request).unwrap().0;
    assert_eq!(
        store
            .guest_media_publication_receipt(guest, &receipt_request, NOW + 1000)
            .unwrap(),
        Some(published.clone())
    );
    let retry = ConversationGuestMediaPublishRequestV1 {
        mutation_id: key(9_008),
        ..request.clone()
    };
    assert_eq!(publish(&retry).unwrap().0, published);
    let (history, parts) = store
        .content_messages_with_parts(&ServerConversationMessagesRequest {
            session: owner.clone(),
            thread_id: thread.clone(),
            before_thread_sequence: None,
            limit: 100,
            now_unix_ms: NOW + 1000,
        })
        .unwrap();
    let saved = history
        .messages
        .iter()
        .find(|entry| entry.message.message_id == published.message_id)
        .unwrap();
    assert_eq!(saved.content, content);
    assert!(!parts.contains_key(&published.message_id), "legacy media publication remains a single row");
    assert_eq!(saved.message.author_member_id, actor);
    assert_eq!(saved.message.author_role_id, "guest_framework");
    assert!(
        !store
            .framework_ingress_batch(&owner.workspace_id)
            .unwrap()
            .iter()
            .any(|event| event.message.thread_id == thread),
        "Guest private images must not enter Host Framework input or memory"
    );
    let mut changed = request.clone();
    changed.mutation_id = key(9_009);
    if let ConversationContentPartV1::Attachment { attachment, .. } = &mut changed.content.parts[1]
    {
        attachment.metadata.sticker = Some(ConversationStickerMetadataV1 {
            id: "changed-metadata".into(),
            tags: vec!["changed".into()],
        });
    }
    changed.text = changed.content.legacy_body();
    assert_eq!(
        publish(&changed).unwrap_err().kind(),
        ServerConversationErrorKind::IdempotencyConflict
    );
    let wrong_receipt = ConversationGuestMediaReceiptRequestV1 {
        content_sha256: "3".repeat(64),
        ..receipt_request.clone()
    };
    assert_eq!(
        store
            .guest_media_publication_receipt(guest, &wrong_receipt, NOW + 1000)
            .unwrap_err()
            .kind(),
        ServerConversationErrorKind::IdempotencyConflict
    );
    let legacy = ServerConversationGuestAiPublishRequest {
        mutation_id: key(9_010),
        ..request.legacy_request()
    };
    assert_eq!(
        store
            .publish_guest_ai_idempotent(
                guest,
                &legacy,
                NOW + 1000,
                &grant("publish", &legacy.mutation_id, &legacy),
                NOW + 86_400_000
            )
            .unwrap_err()
            .kind(),
        ServerConversationErrorKind::IdempotencyConflict,
        "legacy route cannot turn structured content into a text-only receipt"
    );
    client.execute("UPDATE yichen_server.session_capabilities SET capabilities_json='[\"conversation.write\"]' WHERE session_id=$1",&[&guest.session_id]).unwrap();
    assert!(
        store
            .guest_media_publication_receipt(guest, &receipt_request, NOW + 1000)
            .is_err()
    );
    client.execute("UPDATE yichen_server.session_capabilities SET capabilities_json='[\"conversation.read\",\"conversation.write\",\"pixel_room.presence\"]' WHERE session_id=$1",&[&guest.session_id]).unwrap();
    register(
        store,
        guest,
        &ServerConversationGuestAiRegisterRequest {
            mutation_id: key(9_011),
            source_workspace_id: source.into(),
            display_name: "Guest A AI".into(),
            avatar_data_url: None,
            enabled: true,
        },
    );
}

pub(super) fn register_snapshot(
    store: &PostgresConversationStore,
    authority: &yichen_server::NativeConversationMediaAuthorization,
    session: &ServerConversationSessionRequest,
    device: &str,
    id: u64,
) {
    let binding = authority.binding();
    let receipt = TransferCommitReceipt {
        identity: UnifiedTransferIdentity {
            protocol_version: 1,
            source_id: session.workspace_id.clone(),
            transfer_id: format!("synthetic-guest-media-{id}"),
            idempotency_key: format!("synthetic-guest-media-commit-{id}"),
        },
        status: TransferCommitStatus::Committed,
        object: binding.object().unwrap(),
        storage_owner: "synthetic-fixture-host".into(),
        actor: TransferActor::ServerMember {
            member_id: session.member_id.clone(),
            device_id: device.into(),
        },
        size_bytes: binding.blob_ref().byte_length(),
        sha256: binding.blob_ref().sha256().into(),
        receipt_id: format!("synthetic-guest-media-receipt-{id}"),
    };
    store
        .register_media_snapshot(authority, &receipt, NOW + 1000)
        .unwrap();
}
