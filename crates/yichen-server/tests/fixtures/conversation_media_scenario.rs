//! Isolated PG bindings and ledger evidence. Synthetic commit receipts below
//! do not prove image decoding, actual bytes, native admission or H2 transfer.
use super::*;
use yichen_contracts::{
    AuthenticatedTransferContext, ConversationAttachmentMetadataV1,
    ConversationContentAttachmentV1, ConversationContentPartV1, ConversationContentV1,
    ConversationMediaDownloadBindingV1, ConversationMediaPublicationV1, ConversationMediaRefV1,
    ConversationMediaTransferBindingV1, ConversationMediaUploadBindingV1,
    ConversationStickerMetadataV1, PdiRelayScopeV1, TransferActor, TransferChecksumAlgorithm,
    TransferCommitReceipt, TransferCommitStatus, TransferDirection, TransferResumeState,
    UnifiedTransferDescriptor, UnifiedTransferIdentity, UnifiedTransferState,
    VerifiedTransferChunk, pdi_relay_canonical_sha256,
};
use yichen_transfer::{
    CanonicalTransferPreparation, CanonicalTransferPurpose, PostgresTransferStore, TaskVisibility,
    transfer_migration_set,
};

fn content(media: &ConversationMediaRefV1) -> ConversationContentV1 {
    ConversationContentV1 {
        version: 1,
        parts: vec![
            ConversationContentPartV1::Text {
                part_id: "before".into(),
                text: "Before ".into(),
            },
            ConversationContentPartV1::Attachment {
                part_id: "image".into(),
                attachment: ConversationContentAttachmentV1 {
                    media_ref: media.clone(),
                    display_name: "synthetic-sticker.png".into(),
                    metadata: ConversationAttachmentMetadataV1 {
                        meme: None,
                        sticker: Some(ConversationStickerMetadataV1 {
                            id: "synthetic-sticker".into(),
                            tags: vec!["greeting".into(), "agree".into()],
                        }),
                    },
                },
            },
            ConversationContentPartV1::Text {
                part_id: "after".into(),
                text: " After".into(),
            },
        ],
    }
}

fn publication(
    principal: &PersonalConversationPrincipal,
    thread: &str,
    mutation: &str,
    content: &ConversationContentV1,
) -> PersonalConversationContentPublishV1 {
    PersonalConversationContentPublishV1 {
        version: 1,
        request: publish(principal, thread, mutation, &content.legacy_body()),
        content: content.clone(),
    }
}

fn upload(
    thread: &str,
    mutation: &str,
    media: &ConversationMediaRefV1,
) -> ConversationMediaTransferBindingV1 {
    ConversationMediaTransferBindingV1::Upload {
        binding: ConversationMediaUploadBindingV1 {
            version: 1,
            scope: PdiRelayScopeV1::Personal {
                workspace_id: "local".into(),
            },
            conversation_id: thread.into(),
            publication: ConversationMediaPublicationV1::Human {
                mutation_id: mutation.into(),
            },
            media_ref: media.clone(),
        },
    }
}

fn download(
    thread: &str,
    message: &str,
    media: &ConversationMediaRefV1,
) -> ConversationMediaTransferBindingV1 {
    ConversationMediaTransferBindingV1::Download {
        binding: ConversationMediaDownloadBindingV1 {
            version: 1,
            scope: PdiRelayScopeV1::Personal {
                workspace_id: "local".into(),
            },
            conversation_id: thread.into(),
            message_id: message.into(),
            media_ref: media.clone(),
        },
    }
}

fn synthetic_receipt(
    principal: &PersonalConversationPrincipal,
    binding: &ConversationMediaTransferBindingV1,
    mutation: &str,
) -> TransferCommitReceipt {
    TransferCommitReceipt {
        identity: UnifiedTransferIdentity {
            protocol_version: 1,
            source_id: "synthetic-conversation-media-source".into(),
            transfer_id: format!("upload-{mutation}"),
            idempotency_key: format!("commit-{mutation}"),
        },
        status: TransferCommitStatus::Committed,
        object: binding.object().unwrap(),
        storage_owner: "synthetic-native-host".into(),
        actor: TransferActor::TrustedDevice {
            owner_id: principal.person_id().into(),
            device_id: principal.device_id().into(),
        },
        size_bytes: binding.blob_ref().byte_length(),
        sha256: binding.blob_ref().sha256().into(),
        receipt_id: format!("synthetic-receipt-{mutation}"),
    }
}

fn assert_completed_journal_survives_cache_retirement(
    store: &PostgresTransferStore,
    binding: &ConversationMediaTransferBindingV1,
    receipt: &TransferCommitReceipt,
) {
    let purpose = CanonicalTransferPurpose::ConversationMedia(binding.clone());
    let context = AuthenticatedTransferContext {
        source_id: receipt.identity.source_id.clone(),
        actor: receipt.actor.clone(),
        session_binding: "synthetic-current-session".into(),
        connection_epoch: 1,
    };
    let checkpoint = TransferResumeState {
        descriptor: UnifiedTransferDescriptor {
            identity: receipt.identity.clone(),
            direction: TransferDirection::Upload,
            source: binding.object().unwrap(),
            sink: binding.object().unwrap(),
            total_bytes: receipt.size_bytes,
            chunk_bytes: 1,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256,
            expected_sha256: Some(receipt.sha256.clone()),
        },
        actor: context.actor.clone(),
        staging_id: "synthetic-media-stage".into(),
        state: UnifiedTransferState::Queued,
        verified_chunks: vec![],
        verified_sha256: None,
        expires_at_unix_ms: 10_000,
    };
    let identity = &receipt.identity;
    let request_sha = pdi_relay_canonical_sha256(binding).unwrap();
    store
        .claim_canonical_intake_with_purpose(identity, &context.actor, &request_sha, Some(&purpose))
        .unwrap();
    store
        .record_canonical_intake_preparation(
            identity,
            &context.actor,
            &request_sha,
            &purpose,
            &CanonicalTransferPreparation {
                descriptor: checkpoint.descriptor.clone(),
                staging_id: checkpoint.staging_id.clone(),
            },
        )
        .unwrap();
    let mut task = store
        .create_canonical_task_with_purpose(
            &checkpoint,
            &context,
            &request_sha,
            None,
            Some(&purpose),
            TaskVisibility::Private,
            None,
            100,
        )
        .unwrap();
    assert_eq!(task.purpose.as_ref(), Some(&purpose));
    let mut progress = task.progress.clone();
    progress.state = UnifiedTransferState::Admitted;
    task = store
        .save_canonical_task(identity, &progress, task.revision, 0, None, None, 101)
        .unwrap();
    progress.state = UnifiedTransferState::Transferring;
    progress.verified_bytes = receipt.size_bytes;
    progress.verified_chunk_count = 1;
    let chunk = VerifiedTransferChunk {
        offset: 0,
        length: 1,
        sha256: receipt.sha256.clone(),
    };
    task = store
        .save_canonical_task(
            identity,
            &progress,
            task.revision,
            1,
            Some(&chunk),
            None,
            102,
        )
        .unwrap();
    progress.state = UnifiedTransferState::Verifying;
    progress.verified_sha256 = Some(receipt.sha256.clone());
    task = store
        .save_canonical_task(identity, &progress, task.revision, 1, None, None, 103)
        .unwrap();
    progress.state = UnifiedTransferState::Committing;
    task = store
        .save_canonical_task(identity, &progress, task.revision, 1, None, None, 104)
        .unwrap();
    progress.state = UnifiedTransferState::Completed;
    task = store
        .save_canonical_task(
            identity,
            &progress,
            task.revision,
            1,
            None,
            Some(receipt),
            105,
        )
        .unwrap();
    assert!(task.conversation_media_staging_retirement_eligible());
    let accepted_sequence = task.accepted_sequence;
    // There is no physical stage in this synthetic fixture. This checks only
    // that the domain cleanup marker keeps the original operation and receipt.
    let retired = store
        .mark_canonical_cache_retired(identity, task.revision, 106)
        .unwrap();
    assert_eq!(retired.receipt.as_ref(), Some(receipt));
    assert_eq!(retired.accepted_sequence, accepted_sequence);
    assert_eq!(retired.cache_retired_at_unix_ms, Some(106));
    assert_eq!(
        store.canonical_task_by_operation(identity).unwrap(),
        Some(retired.clone())
    );
    assert_eq!(
        store
            .mark_canonical_cache_retired(identity, retired.revision, 107)
            .unwrap(),
        retired
    );
}

#[test]
#[ignore = "requires a fresh owned PostgreSQL 17 fixture; never existing Data"]
fn personal_media_reuses_snapshot_with_exact_publication_pins_and_receipts() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let root = PathBuf::from(
        std::env::var_os("YICHEN_CONVERSATION_MEDIA_PG_ROOT").expect("explicit new fixture root"),
    );
    assert!(!root.exists(), "only a new synthetic root is allowed");
    std::fs::create_dir_all(&root).unwrap();
    let cluster = root.join("Data");
    let credential = BootstrapCredential::from_secret("c".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize(&credential)
        .unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    manager.start().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new("c".repeat(32)).unwrap();
        catalog.ensure_workspace_database(&key).unwrap();
        let target = DatabaseTarget::workspace(&key);
        catalog
            .apply_migrations(&target, &server_migration_set().unwrap())
            .unwrap();
        catalog
            .apply_migrations(&target, &transfer_migration_set().unwrap())
            .unwrap();
        let store = PostgresConversationStore::new(catalog.connect(&target).unwrap());
        let transfers = PostgresTransferStore::new(catalog.connect(&target).unwrap());
        let mut observer = catalog.connect(&target).unwrap();
        let host = native('b', "local", '9');
        let phone = native('c', "phone-source", '8');
        let host_scope = store
            .personal_initialize(&host, &NativeFixture, 10)
            .unwrap();
        let phone_scope = store
            .personal_initialize(&phone, &NativeFixture, 11)
            .unwrap();
        let group = store
            .personal_create_group(
                &host,
                &NativeFixture,
                &PersonalConversationGroupCreate {
                    mutation_id: "media-group".into(),
                    display_name: "Media fixture".into(),
                    participants: vec![PersonalConversationParticipantRef {
                        actor_kind: PersonalConversationActorKind::Human,
                        actor_id: phone.native_principal_id().into(),
                        source_device_id: phone.device_id().into(),
                        source_workspace_id: phone.source_workspace_id().into(),
                    }],
                },
                12,
            )
            .unwrap();
        let PersonalConversationGroupReceipt::Created { group, .. } = group else {
            panic!("expected created group");
        };
        let media = ConversationMediaRefV1 {
            version: 1,
            media_id: "1".repeat(32),
            sha256: "2".repeat(64),
            byte_length: 1,
            mime_type: "image/png".into(),
            width: 1,
            height: 1,
            animated: false,
        };
        let content = content(&media);
        content.validate_message().unwrap();
        let missing = publication(
            &phone,
            &host_scope.public_conversation_id,
            "00000000000000000000000000000001",
            &content,
        );
        assert_eq!(
            store
                .personal_content_publish(&phone, &NativeFixture, &missing, 20)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        let mut published: Vec<yichen_server::PersonalConversationContentMessageV1> = vec![];
        for (index, (thread, mutation)) in [
            (&host_scope.public_conversation_id, "00000000000000000000000000000002"),
            (&host_scope.public_conversation_id, "00000000000000000000000000000003"),
            (&group.conversation_id, "00000000000000000000000000000004"),
            (&group.conversation_id, "00000000000000000000000000000005"),
        ]
        .into_iter()
        .enumerate()
        {
            let now = 200 + index as u64 * 10;
            let binding = upload(thread, mutation, &media);
            let authority = store
                .authorize_personal_media(&phone, &NativeFixture, &binding, now)
                .unwrap();
            let receipt = synthetic_receipt(&phone, &binding, mutation);
            receipt.validate().unwrap();
            if index == 0 {
                assert_completed_journal_survives_cache_retirement(&transfers, &binding, &receipt);
            }
            store
                .register_media_snapshot(&authority, &receipt, now)
                .unwrap();
            store.verify_media_snapshot(&authority).unwrap();
            let other_author = publication(&host, thread, mutation, &content);
            assert_eq!(
                store
                    .personal_content_publish(&host, &NativeFixture, &other_author, now + 1)
                    .unwrap_err()
                    .kind(),
                ServerConversationErrorKind::AccessDenied,
                "another allowed participant cannot borrow the uploader's publication"
            );
            let mut request = publication(&phone, thread, mutation, &content);
            if index == 2 {
                // Both conversations are visible to this device, but their
                // exact publication pins cannot authorize a cross-thread quote.
                request.request.reply_to_message_id = Some(published[0].message.message_id.clone());
                assert_eq!(store.personal_content_publish(&phone, &NativeFixture, &request, now + 1)
                    .unwrap_err().kind(), ServerConversationErrorKind::NotFound);
                request.request.reply_to_message_id = None;
            } else if index % 2 == 1 {
                request.request.reply_to_message_id = Some(published[index - 1].message.message_id.clone());
            }
            let expected_sha = pdi_relay_canonical_sha256(&request).unwrap();
            let committed = store
                .personal_content_publish(&phone, &NativeFixture, &request, now + 2)
                .unwrap();
            assert_eq!(
                store
                    .personal_content_publish(&phone, &NativeFixture, &request, now + 3)
                    .unwrap(),
                committed
            );
            assert_eq!(
                store
                    .personal_content_receipt(
                        &phone,
                        &NativeFixture,
                        mutation,
                        &expected_sha,
                        now + 4
                    )
                    .unwrap(),
                committed
            );
            let PersonalConversationContentReceiptV1::Published {
                request_fingerprint,
                message,
                ..
            } = committed
            else {
                panic!("expected publication receipt");
            };
            assert_eq!(request_fingerprint, expected_sha);
            assert_eq!(message.content, content);
            assert_eq!(message.message.body, content.legacy_body());
            assert_eq!(message.message.reply_to_message_id, request.request.reply_to_message_id);
            if request.request.reply_to_message_id.is_some() {
                let mut changed = request.clone();
                changed.request.reply_to_message_id = None;
                assert_eq!(store.personal_content_publish(&phone, &NativeFixture, &changed, now + 5)
                    .unwrap_err().kind(), ServerConversationErrorKind::IdempotencyConflict);
            }
            let download = download(thread, &message.message.message_id, &media);
            let reader = store
                .authorize_personal_media(&host, &NativeFixture, &download, now + 5)
                .unwrap();
            store.verify_media_snapshot(&reader).unwrap();
            published.push(message);
        }
        for thread in [&host_scope.public_conversation_id, &group.conversation_id] {
            let history = store
                .personal_content_history(&host, &NativeFixture, thread, None, 20, 300)
                .unwrap();
            let expected: Vec<_> = published
                .iter()
                .filter(|entry| &entry.message.conversation_id == thread)
                .collect();
            assert_eq!(expected.len(), 2);
            assert_eq!(history.messages.len(), 2);
            for entry in &expected {
                let mut original_shape = (**entry).clone();
                original_shape.message.reply_to_message_id = None;
                assert!(
                    history.messages.contains(&original_shape),
                    "legacy history must retain exact text/image/text and tags, without the extension"
                );
            }
            let newest = store.personal_presentation_history(&host, &NativeFixture, thread, None, 1, 300).unwrap();
            assert_eq!(newest.messages, vec![expected[1].clone()]);
            assert!(newest.messages[0].message.reply_to_message_id.is_some());
            let older = store.personal_presentation_history(
                &host, &NativeFixture, thread, newest.next_cursor.as_deref(), 1, 300,
            ).unwrap();
            assert_eq!(older.messages, vec![expected[0].clone()]);
            assert!(older.next_cursor.is_none());
        }
        let missing = publication(
            &phone,
            &host_scope.public_conversation_id,
            "00000000000000000000000000000006",
            &content,
        );
        assert_eq!(
            store
                .personal_content_publish(&phone, &NativeFixture, &missing, 301)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied,
            "an existing blob is not a publication-specific upload grant"
        );
        let counts = observer
            .query_one(
                "SELECT
            (SELECT count(*) FROM yichen_server.conversation_media_snapshots WHERE workspace_id=$1),
            (SELECT count(*) FROM yichen_server.conversation_media_uploads WHERE workspace_id=$1),
            (SELECT count(*) FROM yichen_server.conversation_message_media WHERE workspace_id=$1)",
                &[&host_scope.scope_id],
            )
            .unwrap();
        assert_eq!(
            (
                counts.get::<_, i64>(0),
                counts.get::<_, i64>(1),
                counts.get::<_, i64>(2)
            ),
            (1, 4, 4),
            "one immutable snapshot, four exact upload bindings and four message pins"
        );
        let tablet = native('d', "tablet-source", '7');
        for (source, name) in [(&host, "Host AI"), (&phone, "Phone AI"), (&tablet, "Tablet AI")] {
            store
                .personal_profile_publish(source, &NativeFixture, &profile("media-v1", name), 310)
                .unwrap();
            store
                .personal_set_accepting(source, &NativeFixture, true, 311)
                .unwrap();
        }
        let host_directory = store
            .personal_directory(&host, &NativeFixture, None, 20, 312)
            .unwrap();
        let phone_directory = store
            .personal_directory(&phone, &NativeFixture, None, 20, 313)
            .unwrap();
        let tablet_directory = store
            .personal_directory(&tablet, &NativeFixture, None, 20, 314)
            .unwrap();
        let host_to_phone = host_directory.contacts.iter()
            .find(|contact| contact.source_device_id == phone.device_id()
                && contact.source_workspace_id == phone.source_workspace_id()).unwrap();
        let host_to_tablet = host_directory.contacts.iter()
            .find(|contact| contact.source_device_id == tablet.device_id()
                && contact.source_workspace_id == tablet.source_workspace_id()).unwrap();
        let phone_to_host = phone_directory.contacts.iter()
            .find(|contact| contact.source_device_id == host.device_id()
                && contact.source_workspace_id == host.source_workspace_id()).unwrap();
        let tablet_to_host = tablet_directory.contacts.iter()
            .find(|contact| contact.source_device_id == host.device_id()
                && contact.source_workspace_id == host.source_workspace_id()).unwrap();
        let tablet_scope = store.personal_initialize(&tablet, &NativeFixture, 315).unwrap();
        let mut private_downloads = Vec::new();
        for (index, (author, contact, reader, actor)) in [
            (&host, host_to_phone, &phone, host_to_phone.actor_id.as_str()),
            (&phone, phone_to_host, &phone, phone_scope.human_actor_id.as_str()),
            (&host, host_to_tablet, &host, host_scope.human_actor_id.as_str()),
            (&tablet, tablet_to_host, &tablet, tablet_scope.human_actor_id.as_str()),
        ].into_iter().enumerate() {
            let mutation = format!("{:032x}", 7 + index);
            let now = 400 + index as u64 * 10;
            let binding = upload(&contact.conversation_id, &mutation, &media);
            let authority = store.authorize_personal_media(author, &NativeFixture, &binding, now).unwrap();
            store.register_media_snapshot(&authority, &synthetic_receipt(author, &binding, &mutation), now).unwrap();
            let receipt = store.personal_content_publish(author, &NativeFixture,
                &publication(author, &contact.conversation_id, &mutation, &content), now + 1).unwrap();
            let PersonalConversationContentReceiptV1::Published { message, .. } = receipt else {
                panic!("expected private media publication");
            };
            let binding = download(&contact.conversation_id, &message.message.message_id, &media);
            let authority = store.authorize_personal_media(reader, &NativeFixture, &binding, now + 2).unwrap();
            assert_eq!(authority.actor_id(), actor);
            store.verify_media_snapshot(&authority).unwrap();
            private_downloads.push(binding);
        }
        for message in &published {
            let binding = download(&message.message.conversation_id, &message.message.message_id, &media);
            let authority = store.authorize_personal_media(&phone, &NativeFixture, &binding, 450).unwrap();
            assert_eq!(authority.actor_id(), phone_scope.human_actor_id,
                "public/group downloads must keep the existing Human reader, even with a source AI");
        }
        for binding in &private_downloads[2..] {
            assert_eq!(store.authorize_personal_media(&phone, &NativeFixture, binding, 451)
                .unwrap_err().kind(), ServerConversationErrorKind::AccessDenied,
                "Phone may not borrow another device AI or another Human's private thread");
        }
        let wrong_source = native('c', "unrelated-source", '8');
        for source in [&tablet, &wrong_source] {
            assert_eq!(store.authorize_personal_media(source, &NativeFixture, &private_downloads[0], 452)
                .unwrap_err().kind(), ServerConversationErrorKind::AccessDenied,
                "AI membership belongs to the exact person/device/source workspace");
        }
        let ConversationMediaTransferBindingV1::Download { binding: exact } = &private_downloads[0] else {
            unreachable!();
        };
        let mut wrong_media = media.clone();
        wrong_media.sha256 = "3".repeat(64);
        for binding in [
            download(&exact.conversation_id, &published[0].message.message_id, &media),
            download(&phone_to_host.conversation_id, &exact.message_id, &media),
            download(&exact.conversation_id, &exact.message_id, &wrong_media),
            download(&"e".repeat(32), &exact.message_id, &media),
        ] {
            assert_eq!(store.authorize_personal_media(&phone, &NativeFixture, &binding, 453)
                .unwrap_err().kind(), ServerConversationErrorKind::AccessDenied,
                "reader selection cannot replace exact thread/message/media pin authority");
        }
        assert_eq!(store.authorize_personal_media(&phone, &NativeFixture,
            &upload(&host_to_phone.conversation_id, "0000000000000000000000000000000b", &media), 454)
            .unwrap_err().kind(), ServerConversationErrorKind::AccessDenied,
            "AI download membership does not grant Human upload access");
        let accepted_plain = publish(&host, &host_to_phone.conversation_id,
            "0000000000000000000000000000000c", "Accepted before stop");
        let accepted_plain_receipt = store.personal_publish(&host, &NativeFixture, &accepted_plain, 454).unwrap();
        store.personal_stop_accepting(&phone, &NativeFixture, 455).unwrap();
        for (mutation, rich) in [("0000000000000000000000000000000d", false),
            ("0000000000000000000000000000000e", true)] {
            let error = if rich {
                store.personal_content_publish(&host, &NativeFixture,
                    &publication(&host, &host_to_phone.conversation_id, mutation, &content), 456).unwrap_err()
            } else {
                store.personal_publish(&host, &NativeFixture,
                    &publish(&host, &host_to_phone.conversation_id, mutation, "Must remain unsent"), 456).unwrap_err()
            };
            assert_eq!(error.kind(), ServerConversationErrorKind::TargetOffline,
                "the target's explicit accepting=false refuses only new Direct sends");
        }
        assert_eq!(store.personal_publish(&host, &NativeFixture, &accepted_plain, 456).unwrap(), accepted_plain_receipt,
            "an existing receipt wins over later offline state");
        let recovered_content = store.personal_content_publish(&host, &NativeFixture,
            &publication(&host, &host_to_phone.conversation_id, "00000000000000000000000000000007", &content), 456).unwrap();
        let PersonalConversationContentReceiptV1::Published { message: recovered, .. } = recovered_content else {
            panic!("expected original accepted content receipt");
        };
        let ConversationMediaTransferBindingV1::Download { binding: original } = &private_downloads[0] else { unreachable!(); };
        assert_eq!(recovered.message.message_id, original.message_id);
        let rejected: i64 = observer.query_one("SELECT count(*) FROM yichen_server.conversation_mutation_receipts WHERE workspace_id=$1 AND mutation_id IN ($2,$3)",
            &[&host_scope.scope_id, &"0000000000000000000000000000000d", &"0000000000000000000000000000000e"]).unwrap().get(0);
        assert_eq!(rejected, 0, "known-offline rejection must not enqueue or persist a new business send");
        let after_stop = store.authorize_personal_media(&phone, &NativeFixture, &private_downloads[0], 456).unwrap();
        assert_eq!(after_stop.actor_id(), host_to_phone.actor_id,
            "stop accepting does not revoke already-published media history");
        store.verify_media_snapshot(&after_stop).unwrap();
        let file = yichen_contracts::ConversationFileAttachmentV1 {
            file_ref: yichen_contracts::ConversationFileRefV1 {
                version: 1, file_id: "4".repeat(32), sha256: "5".repeat(64),
                byte_length: 0, mime_type: "application/octet-stream".into(),
            },
            display_name: "README".into(),
        };
        let mutation = "0000000000000000000000000000000f";
        let body = yichen_contracts::conversation_file_legacy_body("Human file", std::slice::from_ref(&file)).unwrap();
        let mut text_reply = publish(&host, &group.conversation_id, "00000000000000000000000000000020", "Reply to the real image message");
        text_reply.reply_to_message_id = Some(published[0].message.message_id.clone());
        assert_eq!(store.personal_publish(&host, &NativeFixture, &text_reply, 458).unwrap_err().kind(), ServerConversationErrorKind::NotFound);
        assert!(matches!(store.personal_receipt(&host, &NativeFixture, &text_reply.mutation_id, 458).unwrap(),
            PersonalConversationReceipt::NotFound { .. }));
        text_reply.reply_to_message_id = Some(published[2].message.message_id.clone());
        let text_receipt = store.personal_publish(&host, &NativeFixture, &text_reply, 459).unwrap();
        let PersonalConversationReceipt::Published { message: text_message, .. } = &text_receipt else { panic!("expected text receipt"); };
        assert!(text_reply.matches_message(text_message));
        assert_eq!(store.personal_publish(&host, &NativeFixture, &text_reply, 459).unwrap(), text_receipt);
        assert_eq!(store.personal_receipt(&host, &NativeFixture, &text_reply.mutation_id, 459).unwrap(), text_receipt);
        text_reply.reply_to_message_id = None;
        assert_eq!(store.personal_publish(&host, &NativeFixture, &text_reply, 459).unwrap_err().kind(), ServerConversationErrorKind::IdempotencyConflict);

        let mut file_publish = PersonalConversationFilePublishV1 {
            version: 1, request: publish(&host, &group.conversation_id, mutation, &body),
            files: vec![file.clone()],
        };
        file_publish.request.reply_to_message_id = Some(text_message.message_id.clone());
        assert_eq!(store.personal_file_publish(&host, &NativeFixture, &file_publish, 460).unwrap_err().kind(),
            ServerConversationErrorKind::AccessDenied, "files require the original exact upload pin");
        let binding = ConversationMediaTransferBindingV1::FileUpload {
            binding: yichen_contracts::ConversationFileUploadBindingV1 {
                version: 1, scope: PdiRelayScopeV1::Personal { workspace_id: "local".into() },
                conversation_id: group.conversation_id.clone(),
                publication: ConversationMediaPublicationV1::Human { mutation_id: mutation.into() },
                file_ref: file.file_ref.clone(),
            },
        };
        let authority = store.authorize_personal_media(&host, &NativeFixture, &binding, 461).unwrap();
        store.register_media_snapshot(&authority, &synthetic_receipt(&host, &binding, mutation), 461).unwrap();
        let mut changed = file_publish.clone();
        changed.request.reply_to_message_id = Some(published[0].message.message_id.clone());
        assert_eq!(store.personal_file_publish(&host, &NativeFixture, &changed, 462).unwrap_err().kind(), ServerConversationErrorKind::NotFound);
        let receipt = store.personal_file_publish(&host, &NativeFixture, &file_publish, 462).unwrap();
        let PersonalConversationFileReceiptV1::Published { message, files, .. } = &receipt else {
            panic!("expected file publication");
        };
        assert_eq!(message.body, body);
        assert!(file_publish.request.matches_message(message));
        assert_eq!(files, &file_publish.files);
        let fingerprint = file_publish.request_fingerprint().unwrap();
        assert_eq!(store.personal_file_receipt(&host, &NativeFixture, mutation, &fingerprint, 463).unwrap(), receipt);
        assert_eq!(store.personal_file_publish(&host, &NativeFixture, &file_publish, 464).unwrap(), receipt);
        assert_eq!(store.personal_file_publish(&host, &NativeFixture, &changed, 464).unwrap_err().kind(), ServerConversationErrorKind::IdempotencyConflict);
        let projected = store.personal_presentation_history(&phone, &NativeFixture, &group.conversation_id, None, 1, 465).unwrap();
        assert_eq!(&projected.messages[0].message, message);
        assert!(serde_json::to_value(&projected).unwrap().get("message_parts").is_none());
        let legacy = store.personal_history(&phone, &NativeFixture, &group.conversation_id, None, 1, 465).unwrap();
        assert_eq!(legacy.messages[0].message_id, message.message_id);
        assert!(serde_json::to_value(&legacy).unwrap()["messages"][0].get("reply_to_message_id").is_none());
        let metadata = store.personal_file_metadata(&phone, &NativeFixture, &group.conversation_id,
            std::slice::from_ref(&message.message_id), 465).unwrap();
        assert_eq!(metadata.messages[0].files, file_publish.files);
        let count: i64 = observer.query_one("SELECT count(*) FROM yichen_server.conversation_message_content WHERE workspace_id=$1 AND message_id=$2",
            &[&host_scope.scope_id, &message.message_id]).unwrap().get(0);
        assert_eq!(count, 0, "ordinary files must not become fake content-v1 images");
        let file_download = ConversationMediaTransferBindingV1::FileDownload {
            binding: yichen_contracts::ConversationFileDownloadBindingV1 {
                version: 1, scope: PdiRelayScopeV1::Personal { workspace_id: "local".into() },
                conversation_id: group.conversation_id.clone(), message_id: message.message_id.clone(), file_ref: file.file_ref.clone(),
            },
        };
        let authority = store.authorize_personal_media(&phone, &NativeFixture, &file_download, 466).unwrap();
        store.verify_media_snapshot(&authority).unwrap();
        assert_eq!(store.personal_file_prepare(&host, &NativeFixture, &host_to_phone.conversation_id, 467).unwrap_err().kind(),
            ServerConversationErrorKind::FilesTargetUnsupported, "new file bytes are not an AI input capability");

        let cache_key = RemoteHumanDisplayCacheKey::from_native_scope(host.native_principal_id().into(),
            RemoteHumanDisplayCacheKind::Personal, "6".repeat(64), group.conversation_id.clone()).unwrap();
        let cache_metadata = RemoteHumanDisplayCacheMetadata { display_title: "Cached Human group".into(),
            conversation_kind: yichen_contracts::ServerConversationThreadKind::Group };
        let mut display = serde_json::to_value(message).unwrap();
        display["files"] = serde_json::to_value(files).unwrap();
        let saved = store.remote_human_display_cache_write(&cache_key, vec![display], &cache_metadata, 468).unwrap();
        assert_eq!(saved.anchor_message_id.as_deref(), Some(message.message_id.as_str()));
        let reopened = PostgresConversationStore::new(catalog.connect(&target).unwrap());
        let loaded = reopened.remote_human_display_cache_read(&cache_key, 469).unwrap();
        assert_eq!(loaded.messages, saved.messages, "display cache survives reopening its original profile DB");
        assert_eq!(reopened.remote_human_display_cache_list(&cache_key).unwrap()[0].display_title, cache_metadata.display_title);
        observer.execute("UPDATE yichen_server.remote_human_display_cache SET messages_json='not json' WHERE owner_principal_id=$1 AND source_namespace=$2",
            &[&host.native_principal_id(), &"6".repeat(64)]).unwrap();
        assert!(reopened.remote_human_display_cache_read(&cache_key, 470).unwrap().messages.is_empty());
        assert_eq!(store.personal_file_metadata(&phone, &NativeFixture, &group.conversation_id,
            std::slice::from_ref(&message.message_id), 471).unwrap().messages[0].files, *files,
            "discarding display cache must not mutate authoritative file history");

        store.personal_publish(&phone, &NativeFixture,
            &publish(&phone, &phone_to_host.conversation_id, "00000000000000000000000000000010",
                "Native v1 media input"), 480).unwrap();
        let page = store.personal_pull(&host, &NativeFixture, None, 40, 481).unwrap();
        let event = page.events.iter().find(|event| event.text == "Native v1 media input").unwrap();
        let mut native_content = content.clone();
        let ConversationContentPartV1::Attachment { attachment, .. } = &mut native_content.parts[1] else { unreachable!(); };
        attachment.metadata = ConversationAttachmentMetadataV1 {
            sticker: None,
            meme: Some(yichen_contracts::ConversationMemeMetadataV1 {
                id: "m_native_v1".into(), category: "fixture".into(), tags: vec!["agree".into()],
                variant: yichen_contracts::ConversationMemeVariantV1::Small,
            }),
        };
        let output = json!({"version":1,"content":native_content});
        let reply = PersonalConversationAiPublish {
            publication_id: "pdi-desktop-native-v1-content".into(), event_id: event.event_id.clone(),
            conversation_id: event.conversation.id.clone(), output_sha256: pdi_relay_canonical_sha256(&output).unwrap(), output,
        };
        let response_id = "resp_native_v1_content";
        let binding = ConversationMediaTransferBindingV1::Upload {
            binding: ConversationMediaUploadBindingV1 {
                version: 1, scope: PdiRelayScopeV1::Personal { workspace_id: "local".into() },
                conversation_id: reply.conversation_id.clone(), media_ref: media.clone(),
                publication: ConversationMediaPublicationV1::NativeReply { response_id: response_id.into() },
            },
        };
        assert_eq!(store.authorize_personal_native_ai_media(&host, &NativeFixture, &event.event_id, &binding, 482)
            .unwrap_err().kind(), ServerConversationErrorKind::AccessDenied, "an unconfirmed original event is not media authority");
        assert!(store.personal_native_ai_publish_content(&host, &NativeFixture, &reply, response_id, 482).is_err());
        for principal in [&host, &phone] {
            assert_eq!(store.authorize_personal_media(principal, &NativeFixture, &binding, 482)
                .unwrap_err().kind(), ServerConversationErrorKind::AccessDenied,
                "Human/peer uploads cannot select the native AI branch");
        }
        store.personal_ack(&host, &NativeFixture, std::slice::from_ref(&event.event_id), 483).unwrap();
        assert_eq!(store.authorize_personal_native_ai_media(&phone, &NativeFixture, &event.event_id, &binding, 484)
            .unwrap_err().kind(), ServerConversationErrorKind::AccessDenied, "native AI media is local source only");
        let mut wrong_thread = binding.clone();
        let ConversationMediaTransferBindingV1::Upload { binding: wrong } = &mut wrong_thread else { unreachable!(); };
        wrong.conversation_id = group.conversation_id.clone();
        assert_eq!(store.authorize_personal_native_ai_media(&host, &NativeFixture, &event.event_id, &wrong_thread, 484)
            .unwrap_err().kind(), ServerConversationErrorKind::AccessDenied);
        let mut wrong_reply = reply.clone();
        wrong_reply.conversation_id = group.conversation_id.clone();
        assert_eq!(store.personal_native_ai_publish_content(&host, &NativeFixture, &wrong_reply, response_id, 484)
            .unwrap_err().kind(), ServerConversationErrorKind::AccessDenied);
        let before: i64 = observer.query_one("SELECT count(*) FROM yichen_server.conversation_messages WHERE workspace_id=$1 AND thread_id=$2",
            &[&host_scope.scope_id, &reply.conversation_id]).unwrap().get(0);
        assert_eq!(store.personal_native_ai_publish_content(&host, &NativeFixture, &reply, response_id, 484)
            .unwrap_err().kind(), ServerConversationErrorKind::AccessDenied, "missing completed media must roll back publication");
        assert_eq!(observer.query_one("SELECT count(*) FROM yichen_server.conversation_messages WHERE workspace_id=$1 AND thread_id=$2",
            &[&host_scope.scope_id, &reply.conversation_id]).unwrap().get::<_,i64>(0), before);
        assert!(matches!(store.personal_ai_receipt(&host, &NativeFixture, &reply.publication_id, 484).unwrap(),
            PersonalConversationAiReceipt::NotFound { .. }));
        let authority = store.authorize_personal_native_ai_media(&host, &NativeFixture, &event.event_id, &binding, 485).unwrap();
        assert_eq!(authority.actor_id(), phone_to_host.actor_id);
        let mut commit = synthetic_receipt(&host, &binding, "native-v1-content");
        commit.actor = TransferActor::LocalCaller {
            caller_id: host.native_principal_id().into(), device_id: host.device_id().into(),
        };
        commit.storage_owner = authority.scope_id().into();
        store.register_media_snapshot(&authority, &commit, 485).unwrap();
        let receipt = store.personal_native_ai_publish_content(&host, &NativeFixture, &reply, response_id, 486).unwrap();
        assert_eq!(store.personal_native_ai_publish_content(&host, &NativeFixture, &reply, response_id, 487).unwrap(), receipt);
        assert_eq!(store.personal_ai_receipt(&host, &NativeFixture, &reply.publication_id, 487).unwrap(), receipt);
        let mut conflict = reply.clone();
        conflict.output["content"]["parts"][0]["text"] = json!("Changed body");
        conflict.output_sha256 = pdi_relay_canonical_sha256(&conflict.output).unwrap();
        assert_eq!(store.personal_native_ai_publish_content(&host, &NativeFixture, &conflict, response_id, 488)
            .unwrap_err().kind(), ServerConversationErrorKind::IdempotencyConflict);
        let mut text_wire = reply.clone();
        text_wire.publication_id = "pdi-desktop-no-network-content-upgrade".into();
        assert_eq!(store.personal_ai_publish(&host, &NativeFixture, &text_wire, 488)
            .unwrap_err().kind(), ServerConversationErrorKind::InvalidInput,
            "the original text publication entry keeps rejecting content-v1");
        let message_id: String = observer.query_one("SELECT message_id FROM yichen_server.conversation_guest_ai_reply_receipts WHERE workspace_id=$1 AND publication_id=$2",
            &[&host_scope.scope_id, &reply.publication_id]).unwrap().get(0);
        let history = store.personal_content_history(&phone, &NativeFixture, &reply.conversation_id, None, 40, 489).unwrap();
        let message = history.messages.iter().find(|message| message.message.message_id == message_id).unwrap();
        let mut expected_content = native_content.clone();
        // Native output canonicalizes every text chunk ID, including unsplit text.
        for (index, original) in [(0, "before"), (2, "after")] {
            let ConversationContentPartV1::Text { part_id, .. } = &mut expected_content.parts[index] else { unreachable!(); };
            let digest = pdi_relay_canonical_sha256(&("yichen.conversation.content.part.v1", original, 0_usize)).unwrap();
            *part_id = format!("part-{}", &digest[..32]);
        }
        assert_eq!(message.content, expected_content);
        assert_eq!(message.message.author.actor_id, phone_to_host.actor_id);
        let download = download(&reply.conversation_id, &message_id, &media);
        let reader = store.authorize_personal_media(&phone, &NativeFixture, &download, 489).unwrap();
        assert_eq!(reader.actor_id(), phone_scope.human_actor_id);
        store.verify_media_snapshot(&reader).unwrap();
        eprintln!(
            "media PG: exact image/file pins, native v1 AI content/receipts, Human-first readers and cache isolation passed; no real bytes/H2 asserted"
        );
    }));
    manager.stop(StopReason::ApplicationShutdown).unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
