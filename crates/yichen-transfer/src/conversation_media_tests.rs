use super::*;
use yichen_contracts::{
    ConversationMediaPublicationV1, ConversationMediaUploadBindingV1, PdiRelayScopeV1,
    TransferChecksumAlgorithm, TransferDirection, UnifiedTransferIdentity,
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let mut id = [0; 12];
        getrandom::fill(&mut id).unwrap();
        let path = std::env::temp_dir().join(format!(
            "yichen-conversation-media-{}",
            crate::integrity::hex(&id)
        ));
        Self(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fn cleanup(path: &Path) {
            if let Ok(entries) = fs::read_dir(path) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        cleanup(&path);
                    } else if let Ok(metadata) = path.metadata() {
                        let mut permissions = metadata.permissions();
                        #[allow(clippy::permissions_set_readonly_false)]
                        permissions.set_readonly(false);
                        let _ = fs::set_permissions(&path, permissions);
                        let _ = fs::remove_file(path);
                    }
                }
            }
            let _ = fs::remove_dir(path);
        }
        cleanup(&self.0);
    }
}

fn png() -> Vec<u8> {
    let mut output = Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(2, 3)
        .write_to(&mut output, ImageFormat::Png)
        .unwrap();
    output.into_inner()
}

fn media(bytes: &[u8]) -> ConversationMediaRefV1 {
    ConversationMediaRefV1 {
        version: 1,
        media_id: "a".repeat(32),
        sha256: sha256(bytes),
        byte_length: bytes.len() as u64,
        mime_type: "image/png".into(),
        width: 2,
        height: 3,
        animated: false,
    }
}

fn receiver_task(
    bytes: &[u8],
) -> (
    ConversationMediaTransferBindingV1,
    UnifiedTransferDescriptor,
    TransferActor,
) {
    let media = media(bytes);
    let (_, mut descriptor, actor) = task(media.clone());
    descriptor.direction = TransferDirection::Download;
    descriptor.sink = yichen_contracts::TransferObjectRef {
        domain: "conversation.media".into(),
        object_id: "receiver-cache".into(),
        version: media.sha256.clone(),
        binding_generation: 1,
    };
    let binding = ConversationMediaTransferBindingV1::Download {
        binding: yichen_contracts::ConversationMediaDownloadBindingV1 {
            version: 1,
            scope: PdiRelayScopeV1::Personal {
                workspace_id: "personal".into(),
            },
            conversation_id: "c".repeat(32),
            message_id: "e".repeat(32),
            media_ref: media,
        },
    };
    (binding, descriptor, actor)
}

#[test]
fn received_sidecar_cache_survives_cold_unknown_and_only_retires_after_original_run_release() {
    let root=Fixture::new();let bytes=png();let media=media(&bytes);
    let snapshots=ConversationMediaSnapshotStore::new(root.0.join("source")).unwrap();
    let (binding,descriptor,actor)=task(media.clone());
    let stage=snapshots.prepare_upload("scope","actor",&binding,&descriptor,"source-stage",&actor).unwrap();
    for offset in (0..bytes.len()).step_by(descriptor.chunk_bytes as usize) {
        let length=descriptor.chunk_length(offset as u64).unwrap();snapshots.write_chunk(&stage,offset as u64,&bytes[offset..offset+length as usize]).unwrap();
    }
    snapshots.commit_upload(&stage,&media.sha256).unwrap();let snapshot=snapshots.verified_snapshot("scope",&media).unwrap();
    let beichen=root.0.join("beichen");let person="1".repeat(64);
    let store=crate::ConversationAttachmentStore::new(&beichen,Arc::new(yichen_files::ControlledFileRegistry::default())).unwrap();
    let attachment=store.cache_received_media(&person,&snapshot,"image.png",Some(Default::default()),&"2".repeat(64),10).unwrap();
    assert!(attachment.temporary);
    let materialized=store.materialize_for_sidecar(&person,std::slice::from_ref(&attachment),10).unwrap();
    let path=PathBuf::from(&materialized[0].local_path);
    assert!(path.starts_with(beichen.join(&person).join("conversation-receive-cache").canonicalize().unwrap()));
    assert_eq!(fs::read_dir(beichen.join(&person).join("favorites")).unwrap().count(),0);
    drop(store);
    let store=crate::ConversationAttachmentStore::new(&beichen,Arc::new(yichen_files::ControlledFileRegistry::default())).unwrap();
    assert!(store.received_media_run_holds(&person,100_000_000).unwrap().is_empty());
    assert!(path.is_file(),"unbound/Unknown admission is never expired by time");
    store.bind_received_media_run(&person,&attachment.attachment_id,"run-original").unwrap();
    assert!(store.bind_received_media_run(&person,&attachment.attachment_id,"another-run").is_err());
    let holds=store.received_media_run_holds(&person,200_000_000).unwrap();assert_eq!(holds.len(),1);assert!(path.is_file());
    let mut forged=holds[0].clone();forged.sha256="f".repeat(64);
    assert!(store.release_received_media_run(&person,&forged,200_000_000).is_err());
    store.release_received_media_run(&person,&holds[0],200_000_000).unwrap();
    let expiry=200_000_000+crate::DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS;
    let preview=store.open_preview(&person,&attachment.attachment_id,expiry-10).unwrap();
    store.release_received_media_run(&person,&holds[0],expiry+1).unwrap();assert!(path.is_file(),"a current preview still pins its cache even with a fresh owner proof");
    store.release_preview(&person,&preview.preview_id).unwrap();
    drop(store);
    let store=crate::ConversationAttachmentStore::new(&beichen,Arc::new(yichen_files::ControlledFileRegistry::default())).unwrap();
    let eligible=store.received_media_run_holds(&person,expiry+2).unwrap();assert_eq!(eligible,holds);
    assert!(store.materialize_for_sidecar(&person,std::slice::from_ref(&attachment),expiry+2).is_ok(),"cold cache and ordinary reads do not reuse yesterday's release proof");
    assert!(path.is_file(),"an unavailable/Unknown current owner stays held after the TTL");
    store.release_received_media_run(&person,&holds[0],expiry+3).unwrap();assert!(!path.exists());
    assert!(store.materialize_for_sidecar(&person,&[attachment],expiry+3).is_err());
    assert_eq!(snapshot.read(0,bytes.len() as u32).unwrap(),bytes,"retiring receiver materialization never removes canonical Host source bytes");
}

#[test]
fn completed_receiver_cache_respects_active_pins_unknown_stages_and_old_unmarked_objects() {
    let root = Fixture::new();
    let bytes = png();
    let (binding, descriptor, actor) = receiver_task(&bytes);
    let store = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    let stage = store
        .prepare_receiver(
            "receiver-scope",
            "actor",
            &binding,
            &descriptor,
            "read-one",
            &actor,
        )
        .unwrap();
    for offset in (0..bytes.len()).step_by(descriptor.chunk_bytes as usize) {
        let length = descriptor.chunk_length(offset as u64).unwrap();
        store
            .write_chunk(
                &stage,
                offset as u64,
                &bytes[offset..offset + length as usize],
            )
            .unwrap();
    }
    store
        .commit_upload(&stage, binding.blob_ref().sha256())
        .unwrap();
    let completed = completed_task(
        binding.clone(),
        descriptor.clone(),
        actor.clone(),
        "read-one",
        "native-owner",
    );
    let receipt = completed.receipt.clone().unwrap();
    let snapshot = store
        .completed_receiver_media_snapshot(&stage, &receipt, "native-owner", 10)
        .unwrap();
    let marker=fs::read_dir(store.root.join("receiver-cache-markers")).unwrap().next().unwrap().unwrap().path();
    let original_marker=fs::read(&marker).unwrap();
    let recorded:serde_json::Value=serde_json::from_slice(&original_marker).unwrap();
    assert_eq!(recorded["expires_at_unix_ms"],10+crate::DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS);
    let reconfigured=ConversationMediaSnapshotStore::new_with_receiver_cache_retention(&root.0,1234).unwrap();
    let repeated=reconfigured.completed_receiver_media_snapshot(&stage,&receipt,"native-owner",1000).unwrap();
    assert_eq!(fs::read(&marker).unwrap(),original_marker,"completion retry preserves the old owner deadline under a new policy");
    drop(repeated);
    let expiry=10+crate::DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS;
    store
        .retire_receiver_staging(&stage, &receipt, "native-owner")
        .unwrap();
    assert_eq!(
        store.purge_completed_receiver_cache(expiry+1).unwrap(),
        0,
        "active preview/sidecar snapshot pins retain bytes"
    );
    drop(snapshot);
    let unknown = store
        .prepare_receiver(
            "receiver-scope",
            "actor",
            &binding,
            &descriptor,
            "unknown-read",
            &actor,
        )
        .unwrap();
    assert_eq!(
        store.purge_completed_receiver_cache(expiry+1).unwrap(),
        0,
        "no unresolved stage may lose its shared bytes"
    );
    assert!(store.is_committed(&unknown).unwrap());
    let mut cancelled = completed_task(
        binding.clone(),
        descriptor.clone(),
        actor.clone(),
        "unknown-read",
        "native-owner",
    );
    cancelled.progress.state = yichen_contracts::UnifiedTransferState::Cancelled;
    cancelled.receipt = None;
    store.retire_task_staging(&cancelled).unwrap();
    assert_eq!(store.purge_completed_receiver_cache(expiry+1).unwrap(), 1);
    assert!(
        !store
            .receiver_blob_available("receiver-scope", &binding)
            .unwrap()
    );
    assert_eq!(
        completed.receipt,
        Some(receipt.clone()),
        "retiring a cache never rewrites canonical terminal evidence"
    );

    let legacy = store
        .prepare_receiver(
            "receiver-scope",
            "actor",
            &binding,
            &descriptor,
            "legacy-read",
            &actor,
        )
        .unwrap();
    remove_terminal_file(
        &store
            .stage_directory(&legacy)
            .join("receiver-cache-candidate-v1.json"),
    )
    .unwrap();
    for offset in (0..bytes.len()).step_by(descriptor.chunk_bytes as usize) {
        let length = descriptor.chunk_length(offset as u64).unwrap();
        store
            .write_chunk(
                &legacy,
                offset as u64,
                &bytes[offset..offset + length as usize],
            )
            .unwrap();
    }
    store
        .commit_upload(&legacy, binding.blob_ref().sha256())
        .unwrap();
    let snapshot = store
        .completed_receiver_media_snapshot(&legacy, &receipt, "native-owner", 20)
        .unwrap();
    store
        .retire_receiver_staging(&legacy, &receipt, "native-owner")
        .unwrap();
    drop(snapshot);
    assert_eq!(
        store.purge_completed_receiver_cache(9_000_000).unwrap(),
        0,
        "old unmarked objects are not adopted for deletion"
    );
    assert!(
        store
            .receiver_blob_available("receiver-scope", &binding)
            .unwrap()
    );
}

#[test]
fn receiver_intent_rotation_requires_the_exact_original_completed_receipt_and_survives_reopen() {
    let root = Fixture::new();
    let bytes = png();
    let (binding, descriptor, actor) = receiver_task(&bytes);
    let store = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    let base = "1".repeat(64);
    assert_eq!(store.receiver_operation_id(&base, &binding).unwrap(), base);
    let receipt = completed_task(
        binding.clone(),
        descriptor.clone(),
        actor.clone(),
        "read",
        "native-owner",
    )
    .receipt
    .unwrap();
    let mut wrong = receipt.clone();
    wrong.sha256 = "0".repeat(64);
    assert_eq!(
        store.advance_completed_receiver_intent(
            &base,
            &base,
            &binding,
            &descriptor,
            &actor,
            &wrong
        ),
        Err(CoreError::ReceiptMismatch)
    );
    assert_eq!(store.receiver_operation_id(&base, &binding).unwrap(), base);
    let next = store
        .advance_completed_receiver_intent(&base, &base, &binding, &descriptor, &actor, &receipt)
        .unwrap();
    assert_ne!(next, base);
    let reopened = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    assert_eq!(
        reopened.receiver_operation_id(&base, &binding).unwrap(),
        next,
        "a failed/Unknown retry keeps the selected intent, not a new id"
    );
    assert_eq!(
        reopened
            .advance_completed_receiver_intent(
                &base,
                &base,
                &binding,
                &descriptor,
                &actor,
                &receipt
            )
            .unwrap(),
        next,
        "stale concurrent completion must not rotate a newer Unknown intent"
    );
}

fn task(
    media: ConversationMediaRefV1,
) -> (
    ConversationMediaTransferBindingV1,
    UnifiedTransferDescriptor,
    TransferActor,
) {
    let binding = ConversationMediaTransferBindingV1::Upload {
        binding: ConversationMediaUploadBindingV1 {
            version: 1,
            scope: PdiRelayScopeV1::Personal {
                workspace_id: "personal".into(),
            },
            conversation_id: "c".repeat(32),
            publication: ConversationMediaPublicationV1::Human {
                mutation_id: "d".repeat(32),
            },
            media_ref: media,
        },
    };
    let object = binding.object().unwrap();
    let descriptor = UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity {
            protocol_version: 1,
            source_id: "personal-source".into(),
            transfer_id: "media-task".into(),
            idempotency_key: "media-operation".into(),
        },
        direction: TransferDirection::Upload,
        source: object.clone(),
        sink: object,
        total_bytes: binding.blob_ref().byte_length(),
        chunk_bytes: 64,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: Some(binding.blob_ref().sha256().to_owned()),
    };
    let actor = TransferActor::TrustedDevice {
        owner_id: "owner".into(),
        device_id: "device".into(),
    };
    (binding, descriptor, actor)
}

fn completed_task(
    binding: ConversationMediaTransferBindingV1,
    descriptor: UnifiedTransferDescriptor,
    actor: TransferActor,
    staging_id: &str,
    storage_owner: &str,
) -> crate::CanonicalTransferTask {
    let receipt = yichen_contracts::TransferCommitReceipt {
        identity: descriptor.identity.clone(),
        status: yichen_contracts::TransferCommitStatus::Committed,
        object: descriptor.sink.clone(),
        storage_owner: storage_owner.into(),
        actor: actor.clone(),
        size_bytes: descriptor.total_bytes,
        sha256: binding.blob_ref().sha256().to_owned(),
        receipt_id: "original-media-receipt".into(),
    };
    crate::CanonicalTransferTask {
        progress: crate::core::TransferSessionProgress {
            state: yichen_contracts::UnifiedTransferState::Completed,
            verified_bytes: descriptor.total_bytes,
            verified_chunk_count: descriptor
                .total_bytes
                .div_ceil(u64::from(descriptor.chunk_bytes))
                as u32,
            verified_sha256: descriptor.expected_sha256.clone(),
        },
        descriptor,
        actor,
        request_sha256: "f".repeat(64),
        purpose: Some(crate::CanonicalTransferPurpose::ConversationMedia(binding)),
        receiver_intent: None,
        receiver_acceptance: None,
        staging_id: staging_id.into(),
        expires_at_unix_ms: 100_000,
        visibility: crate::TaskVisibility::Private,
        display_name: None,
        accepted_sequence: 1,
        revision: 2,
        sent_bytes: 0,
        receipt: Some(receipt),
        userdata_finalization: None,
        created_at_unix_ms: 1,
        updated_at_unix_ms: 2,
        disconnected_at_unix_ms: None,
        terminal_reason: None,
        cache_retired_at_unix_ms: None,
        last_activity_at_unix_ms: 2,
    }
}

fn file_task(
    bytes: &[u8],
    direction: TransferDirection,
) -> (
    ConversationMediaTransferBindingV1,
    UnifiedTransferDescriptor,
    TransferActor,
) {
    let file = ConversationFileRefV1 {
        version: 1,
        file_id: "a".repeat(32),
        sha256: sha256(bytes),
        byte_length: bytes.len() as u64,
        mime_type: "application/octet-stream".into(),
    };
    let scope = PdiRelayScopeV1::Personal {
        workspace_id: "personal".into(),
    };
    let binding = match direction {
        TransferDirection::Upload => ConversationMediaTransferBindingV1::FileUpload {
            binding: yichen_contracts::ConversationFileUploadBindingV1 {
                version: 1,
                scope,
                conversation_id: "c".repeat(32),
                publication: ConversationMediaPublicationV1::Human {
                    mutation_id: "d".repeat(32),
                },
                file_ref: file,
            },
        },
        TransferDirection::Download => ConversationMediaTransferBindingV1::FileDownload {
            binding: yichen_contracts::ConversationFileDownloadBindingV1 {
                version: 1,
                scope,
                conversation_id: "c".repeat(32),
                message_id: "e".repeat(32),
                file_ref: file,
            },
        },
        _ => unreachable!(),
    };
    let object = binding.object().unwrap();
    let descriptor = UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity {
            protocol_version: 1,
            source_id: "personal-source".into(),
            transfer_id: "file-task".into(),
            idempotency_key: "file-operation".into(),
        },
        direction,
        source: object.clone(),
        sink: object,
        total_bytes: bytes.len() as u64,
        chunk_bytes: 64,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: Some(binding.blob_ref().sha256().into()),
    };
    let actor = TransferActor::TrustedDevice {
        owner_id: "owner".into(),
        device_id: "device".into(),
    };
    (binding, descriptor, actor)
}

#[test]
fn conversation_file_preview_respects_video_container_range_and_lease() {
    use crate::ConversationAttachmentStore;
    use std::sync::Arc;
    use yichen_files::ControlledFileRegistry;

    let mp4 = b"\0\0\0\x18ftypisom\0\0\x02\0isommp42\0\0\0\x0cmdat\x01\x02\x03\x04";
    let webm = b"\x1a\x45\xdf\xa3\x87\x42\x82\x84webm\x18\x53\x80\x67\xff";
    for (mime, bytes, supported) in [
        ("video/mp4", mp4.as_slice(), true),
        ("video/webm", webm.as_slice(), true),
        ("video/webm", mp4.as_slice(), false),
        ("video/mp4", &mp4[..16], false),
        ("video/mp4", b"<html>renamed file</html>", false),
        ("video/webm", b"\x1a\x45\xdf\xa3\x8b\x42\x82\x88matroska", false),
        ("application/octet-stream", webm.as_slice(), false),
    ] {
        let root = Fixture::new();
        let store = ConversationMediaSnapshotStore::new(root.0.join("snapshots")).unwrap();
        let (mut binding, mut descriptor, actor) = file_task(bytes, TransferDirection::Upload);
        let ConversationMediaTransferBindingV1::FileUpload { binding: upload } = &mut binding else {
            unreachable!()
        };
        upload.file_ref.mime_type = mime.into();
        descriptor.source = binding.object().unwrap();
        descriptor.sink = descriptor.source.clone();
        let stage = store.prepare_upload("scope", "actor", &binding, &descriptor, "video-stage", &actor).unwrap();
        store.write_chunk(&stage, 0, bytes).unwrap();
        let file = binding.file_ref().unwrap();
        store.commit_upload(&stage, &file.sha256).unwrap();
        let snapshot = store.verified_file_snapshot("scope", file).unwrap();
        let previews = ConversationAttachmentStore::new(
            root.0.join("previews"), Arc::new(ControlledFileRegistry::default()),
        ).unwrap();
        let owner = "1".repeat(64);
        let result = previews.open_file_snapshot_preview(&owner, snapshot, 100);
        if !supported {
            assert_eq!(result.unwrap_err().kind(), crate::TransferErrorKind::InvalidRequest);
            continue;
        }
        let lease = result.unwrap();
        let part = previews.read_preview(&lease.preview_id, Some((4, Some(10))), 101).unwrap();
        assert_eq!((part.mime_type.as_str(), part.bytes.as_slice()), (mime, &bytes[4..11]));
        previews.release_preview(&owner, &lease.preview_id).unwrap();
        assert!(previews.read_preview(&lease.preview_id, None, 102).is_err());
    }
}

#[test]
fn opaque_files_keep_the_original_stage_receipt_and_scope_without_image_decoding() {
    let root = Fixture::new();
    let bytes = b"ordinary file bytes\0not an image";
    let (binding, descriptor, actor) = file_task(bytes, TransferDirection::Upload);
    assert!(binding.media_ref().is_none());
    let file = binding.file_ref().unwrap();
    let store = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    let stage = store
        .prepare_upload(
            "scope",
            "actor",
            &binding,
            &descriptor,
            "file-stage",
            &actor,
        )
        .unwrap();
    assert!(
        store
            .prepare_receiver(
                "scope",
                "actor",
                &binding,
                &descriptor,
                "file-stage",
                &actor
            )
            .is_err()
    );
    store.write_chunk(&stage, 0, bytes).unwrap();
    assert_eq!(
        store.commit_upload(&stage, &"0".repeat(64)),
        Err(CoreError::Integrity)
    );
    let reopened = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    let stage = reopened
        .bind_upload(
            "scope",
            "actor",
            &binding,
            &descriptor,
            "file-stage",
            &actor,
        )
        .unwrap();
    reopened.commit_upload(&stage, &file.sha256).unwrap();
    let snapshot = reopened.verified_file_snapshot("scope", file).unwrap();
    assert_eq!(snapshot.file_ref(), file);
    assert_eq!(snapshot.read(0, bytes.len() as u32).unwrap(), bytes);
    assert!(reopened.verify_file_snapshot("other-scope", file).is_err());
    assert!(reopened.verify_snapshot("scope", &media(bytes)).is_err());
    let mut changed = file.clone();
    changed.mime_type = "text/plain".into();
    assert!(reopened.verify_file_snapshot("scope", &changed).is_err());
    let complete = completed_task(binding, descriptor, actor, "file-stage", "scope");
    reopened.retire_task_staging(&complete).unwrap();
    assert_eq!(snapshot.read(0, bytes.len() as u32).unwrap(), bytes);
}

#[test]
fn ordinary_file_snapshot_exact_missing_parts_are_unavailable() {
    for part in ["object", "content", "manifest.json"] {
        let root = Fixture::new();
        let bytes = b"owned ordinary file";
        let (binding, descriptor, actor) = file_task(bytes, TransferDirection::Upload);
        let file = binding.file_ref().unwrap();
        let store = ConversationMediaSnapshotStore::new(&root.0).unwrap();
        let stage = store
            .prepare_upload(
                "scope",
                "actor",
                &binding,
                &descriptor,
                "file-stage",
                &actor,
            )
            .unwrap();
        store.write_chunk(&stage, 0, bytes).unwrap();
        store.commit_upload(&stage, &file.sha256).unwrap();
        assert_eq!(store.file_snapshot_available("scope", file), Ok(true));
        let content = store.file_snapshot_path("scope", file).unwrap();
        let object = content.parent().unwrap();
        if part == "object" {
            fs::rename(object, object.with_file_name("removed-file")).unwrap();
        } else {
            let missing = object.join(part);
            let mut permissions = fs::metadata(&missing).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            fs::set_permissions(&missing, permissions).unwrap();
            fs::remove_file(missing).unwrap();
        }
        assert_eq!(store.file_snapshot_available("scope", file), Ok(false));
        assert_eq!(
            store.verify_file_snapshot("scope", file),
            Err(CoreError::StorageUnavailable)
        );
    }
}

#[test]
fn ordinary_file_snapshot_base_storage_and_io_errors_are_not_missing() {
    let root = Fixture::new();
    let store = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    let (binding, _, _) = file_task(b"ordinary file", TransferDirection::Upload);
    assert_eq!(
        store.file_snapshot_available("scope", binding.file_ref().unwrap()),
        Err(CoreError::StorageUnavailable),
        "missing shared parent directories are not a missing file object"
    );
    fs::remove_dir(&root.0).unwrap();
    assert_eq!(
        store.file_snapshot_available("scope", binding.file_ref().unwrap()),
        Err(CoreError::StorageUnavailable)
    );
    for kind in [
        std::io::ErrorKind::PermissionDenied,
        std::io::ErrorKind::Other,
    ] {
        assert_eq!(
            storage(std::io::Error::from(kind)),
            CoreError::StorageUnavailable
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let root = Fixture::new();
        let bytes = b"owned ordinary file";
        let (binding, descriptor, actor) = file_task(bytes, TransferDirection::Upload);
        let file = binding.file_ref().unwrap();
        let store = ConversationMediaSnapshotStore::new(&root.0).unwrap();
        let stage = store
            .prepare_upload(
                "scope",
                "actor",
                &binding,
                &descriptor,
                "file-stage",
                &actor,
            )
            .unwrap();
        store.write_chunk(&stage, 0, bytes).unwrap();
        store.commit_upload(&stage, &file.sha256).unwrap();
        let manifest = store
            .file_snapshot_path("scope", file)
            .unwrap()
            .parent()
            .unwrap()
            .join("manifest.json");
        let held = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(manifest)
            .unwrap();
        assert_eq!(
            store.file_snapshot_available("scope", file),
            Err(CoreError::StorageUnavailable)
        );
        drop(held);
        assert_eq!(store.file_snapshot_available("scope", file), Ok(true));
    }
}

#[test]
fn ordinary_file_snapshot_corruption_keeps_its_original_error() {
    let root = Fixture::new();
    let bytes = b"owned ordinary file";
    let (binding, descriptor, actor) = file_task(bytes, TransferDirection::Upload);
    let file = binding.file_ref().unwrap();
    let store = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    let stage = store
        .prepare_upload(
            "scope",
            "actor",
            &binding,
            &descriptor,
            "file-stage",
            &actor,
        )
        .unwrap();
    store.write_chunk(&stage, 0, bytes).unwrap();
    store.commit_upload(&stage, &file.sha256).unwrap();
    let content = store.file_snapshot_path("scope", file).unwrap();
    let mut permissions = fs::metadata(&content).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(&content, permissions).unwrap();
    fs::write(&content, b"short").unwrap();
    assert_eq!(
        store.file_snapshot_available("scope", file),
        Err(CoreError::Integrity)
    );
    assert_eq!(
        store.verify_file_snapshot("scope", file),
        Err(CoreError::Integrity)
    );
    fs::write(&content, bytes).unwrap();
    let manifest = content.parent().unwrap().join("manifest.json");
    let mut permissions = fs::metadata(&manifest).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(&manifest, permissions).unwrap();
    fs::write(manifest, b"{").unwrap();
    assert_eq!(
        store.file_snapshot_available("scope", file),
        Err(CoreError::Integrity)
    );
    assert_eq!(
        store.verify_file_snapshot("scope", file),
        Err(CoreError::Integrity)
    );
}

#[test]
fn file_receiver_and_empty_file_share_the_canonical_manifest_without_new_state() {
    let root = Fixture::new();
    let store = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    for bytes in [b"received opaque file".as_slice(), b"".as_slice()] {
        let (mut binding, mut descriptor, actor) = file_task(bytes, TransferDirection::Download);
        if bytes.is_empty() {
            let ConversationMediaTransferBindingV1::FileDownload { binding } = &mut binding else {
                unreachable!()
            };
            binding.file_ref.file_id = "b".repeat(32);
            descriptor.source = ConversationMediaTransferBindingV1::FileDownload {
                binding: binding.clone(),
            }
            .object()
            .unwrap();
            descriptor.sink = descriptor.source.clone();
        }
        let stage_id = if bytes.is_empty() {
            "empty-stage"
        } else {
            "receiver-stage"
        };
        let stage = store
            .prepare_receiver("receiver", "actor", &binding, &descriptor, stage_id, &actor)
            .unwrap();
        assert!(
            store
                .bind_upload("receiver", "actor", &binding, &descriptor, stage_id, &actor)
                .is_err()
        );
        if !bytes.is_empty() {
            store.write_chunk(&stage, 0, bytes).unwrap();
            store
                .record_receiver_chunk(
                    &stage,
                    &yichen_contracts::VerifiedTransferChunk {
                        offset: 0,
                        length: bytes.len() as u32,
                        sha256: sha256(bytes),
                    },
                )
                .unwrap();
        }
        store
            .commit_upload(&stage, binding.blob_ref().sha256())
            .unwrap();
        let snapshot = store
            .verified_file_snapshot("receiver", binding.file_ref().unwrap())
            .unwrap();
        let complete = completed_task(binding, descriptor, actor, stage_id, "host-owner");
        store
            .retire_receiver_staging(&stage, complete.receipt.as_ref().unwrap(), "host-owner")
            .unwrap();
        if bytes.is_empty() {
            assert_eq!(snapshot.file_ref().byte_length, 0);
            assert!(snapshot.read(0, 1).is_err());
        } else {
            assert_eq!(snapshot.read(0, bytes.len() as u32).unwrap(), bytes);
        }
    }
}

#[test]
fn media_stage_retirement_requires_exact_terminal_facts_and_preserves_the_message_blob() {
    let root = Fixture::new();
    let bytes = png();
    let (binding, descriptor, actor) = task(media(&bytes));
    let store = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    let stage = store
        .prepare_upload("scope", "actor", &binding, &descriptor, "stage", &actor)
        .unwrap();
    let mut offset = 0;
    while offset < descriptor.total_bytes {
        let length = descriptor.chunk_length(offset).unwrap();
        store
            .write_chunk(
                &stage,
                offset,
                &bytes[offset as usize..(offset + u64::from(length)) as usize],
            )
            .unwrap();
        offset += u64::from(length);
    }
    store
        .commit_upload(&stage, binding.blob_ref().sha256())
        .unwrap();
    let complete = completed_task(binding.clone(), descriptor, actor, "stage", "scope");
    for state in [
        yichen_contracts::UnifiedTransferState::Paused,
        yichen_contracts::UnifiedTransferState::Disconnected,
        yichen_contracts::UnifiedTransferState::Committing,
        yichen_contracts::UnifiedTransferState::EffectUncertain,
    ] {
        let mut uncertain = complete.clone();
        uncertain.progress.state = state;
        assert!(!uncertain.conversation_media_staging_retirement_eligible());
        assert_eq!(
            store.retire_task_staging(&uncertain),
            Err(CoreError::InvalidState)
        );
    }
    let mut wrong_receipt = complete.clone();
    wrong_receipt.receipt.as_mut().unwrap().sha256 = "0".repeat(64);
    assert!(!wrong_receipt.conversation_media_staging_retirement_eligible());
    let mut wrong_actor = complete.clone();
    wrong_actor.actor = TransferActor::TrustedDevice {
        owner_id: "other".into(),
        device_id: "device".into(),
    };
    wrong_actor.receipt.as_mut().unwrap().actor = wrong_actor.actor.clone();
    assert_eq!(
        store.retire_task_staging(&wrong_actor),
        Err(CoreError::Conflict)
    );
    store.retire_task_staging(&complete).unwrap();
    store.retire_task_staging(&complete).unwrap();
    assert!(store.read_chunk(&stage, 0, 1).is_err());
    assert_eq!(
        store
            .read_snapshot("scope", binding.media_ref().unwrap(), 0, bytes.len() as u32)
            .unwrap(),
        bytes
    );
    let mut legacy = complete;
    legacy.purpose = None;
    assert!(!legacy.conversation_media_staging_retirement_eligible());
}

#[test]
fn failed_media_stage_is_retired_without_turning_unknown_or_old_purposes_into_terminal_success() {
    let root = Fixture::new();
    let bytes = png();
    let (binding, descriptor, actor) = task(media(&bytes));
    let store = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    for state in [
        yichen_contracts::UnifiedTransferState::Failed,
        yichen_contracts::UnifiedTransferState::Cancelled,
        yichen_contracts::UnifiedTransferState::Revoked,
    ] {
        let stage_id = format!("stage-{state:?}");
        let stage = store
            .prepare_upload("scope", "actor", &binding, &descriptor, &stage_id, &actor)
            .unwrap();
        store
            .write_chunk(
                &stage,
                0,
                &bytes[..descriptor.chunk_length(0).unwrap() as usize],
            )
            .unwrap();
        let mut failed = completed_task(
            binding.clone(),
            descriptor.clone(),
            actor.clone(),
            &stage_id,
            "scope",
        );
        failed.progress.state = state;
        failed.receipt = None;
        assert!(failed.conversation_media_staging_retirement_eligible());
        store.retire_task_staging(&failed).unwrap();
        assert!(store.read_chunk(&stage, 0, 1).is_err());
    }
}

#[test]
fn original_scope_actor_binding_and_chunks_survive_cold_reopen_without_a_second_task_journal() {
    let root = Fixture::new();
    let bytes = png();
    let (binding, descriptor, actor) = task(media(&bytes));
    let store = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    let stage = store
        .prepare_upload(
            "native-scope-a",
            "actor-a",
            &binding,
            &descriptor,
            "original-stage",
            &actor,
        )
        .unwrap();
    let mut offset = 0;
    while offset < descriptor.total_bytes {
        let length = descriptor.chunk_length(offset).unwrap();
        let chunk = &bytes[offset as usize..(offset + u64::from(length)) as usize];
        store.write_chunk(&stage, offset, chunk).unwrap();
        store.write_chunk(&stage, offset, chunk).unwrap();
        assert_eq!(store.read_chunk(&stage, offset, length).unwrap(), chunk);
        offset += u64::from(length);
    }
    assert!(
        store
            .verify_snapshot("native-scope-a", binding.media_ref().unwrap())
            .is_err()
    );
    let reopened = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    let same = reopened
        .prepare_upload(
            "native-scope-a",
            "actor-a",
            &binding,
            &descriptor,
            "original-stage",
            &actor,
        )
        .unwrap();
    reopened
        .commit_upload(&same, binding.blob_ref().sha256())
        .unwrap();
    reopened
        .commit_upload(&same, binding.blob_ref().sha256())
        .unwrap();
    assert_eq!(
        reopened
            .read_snapshot(
                "native-scope-a",
                binding.media_ref().unwrap(),
                0,
                bytes.len() as u32
            )
            .unwrap(),
        bytes
    );
    assert!(
        reopened
            .verify_snapshot("native-scope-b", binding.media_ref().unwrap())
            .is_err()
    );
    let mut replaced = binding.clone();
    let ConversationMediaTransferBindingV1::Upload { binding: changed } = &mut replaced else {
        panic!()
    };
    changed.publication = ConversationMediaPublicationV1::Human {
        mutation_id: "e".repeat(32),
    };
    assert!(matches!(
        reopened.prepare_upload(
            "native-scope-a",
            "actor-a",
            &replaced,
            &descriptor,
            "original-stage",
            &actor
        ),
        Err(CoreError::Conflict)
    ));
}

#[test]
fn image_validation_rejects_false_mime_dimensions_animation_and_truncated_payload() {
    let bytes = png();
    let original = media(&bytes);
    validate_conversation_media_bytes(&original, &bytes).unwrap();
    let mut wrong = original.clone();
    wrong.mime_type = "image/jpeg".into();
    assert_eq!(
        validate_conversation_media_bytes(&wrong, &bytes),
        Err(CoreError::Integrity)
    );
    let mut wrong = original.clone();
    wrong.width = 3;
    assert!(validate_conversation_media_bytes(&wrong, &bytes).is_err());
    let mut wrong = original.clone();
    wrong.animated = true;
    assert!(validate_conversation_media_bytes(&wrong, &bytes).is_err());
    let truncated = &bytes[..bytes.len() / 2];
    let mut wrong = original;
    wrong.byte_length = truncated.len() as u64;
    wrong.sha256 = sha256(truncated);
    assert!(validate_conversation_media_bytes(&wrong, truncated).is_err());
}

#[test]
fn gif_animation_is_fully_decoded_and_not_silently_reduced_to_first_frame() {
    let mut bytes = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
        encoder
            .encode_frame(image::Frame::new(image::RgbaImage::new(2, 3)))
            .unwrap();
        encoder
            .encode_frame(image::Frame::new(image::RgbaImage::from_pixel(
                2,
                3,
                image::Rgba([1, 2, 3, 255]),
            )))
            .unwrap();
    }
    let mut reference = media(&bytes);
    reference.mime_type = "image/gif".into();
    reference.animated = true;
    validate_conversation_media_bytes(&reference, &bytes).unwrap();
    reference.animated = false;
    assert_eq!(
        validate_conversation_media_bytes(&reference, &bytes),
        Err(CoreError::Integrity)
    );
}

#[test]
fn immutable_blob_can_be_pinned_by_another_original_publication_without_rebinding_its_stage() {
    let root = Fixture::new();
    let bytes = png();
    let (binding, descriptor, actor) = task(media(&bytes));
    let store = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    let stage = store
        .prepare_upload("scope", "actor", &binding, &descriptor, "stage-one", &actor)
        .unwrap();
    let mut offset = 0;
    while offset < descriptor.total_bytes {
        let length = descriptor.chunk_length(offset).unwrap();
        store
            .write_chunk(
                &stage,
                offset,
                &bytes[offset as usize..(offset + u64::from(length)) as usize],
            )
            .unwrap();
        offset += u64::from(length);
    }
    store
        .commit_upload(&stage, binding.blob_ref().sha256())
        .unwrap();
    let mut next = binding.clone();
    let ConversationMediaTransferBindingV1::Upload { binding: upload } = &mut next else {
        unreachable!()
    };
    upload.publication = ConversationMediaPublicationV1::Human {
        mutation_id: "f".repeat(32),
    };
    let mut next_descriptor = descriptor.clone();
    next_descriptor.identity.transfer_id = "another-original-task".into();
    next_descriptor.identity.idempotency_key = "another-original-operation".into();
    let next_stage = store
        .prepare_upload(
            "scope",
            "actor",
            &next,
            &next_descriptor,
            "stage-two",
            &actor,
        )
        .unwrap();
    assert!(store.is_committed(&next_stage).unwrap());
    store
        .commit_upload(&next_stage, next.blob_ref().sha256())
        .unwrap();
    let mut corrupt = next.clone();
    let ConversationMediaTransferBindingV1::Upload { binding: upload } = &mut corrupt else {
        unreachable!()
    };
    upload.media_ref.width += 1;
    let corrupt_stage = store
        .prepare_upload(
            "scope",
            "actor",
            &corrupt,
            &next_descriptor,
            "stage-three",
            &actor,
        )
        .unwrap();
    assert_eq!(store.is_committed(&corrupt_stage), Err(CoreError::Conflict));
}

#[test]
fn receiver_chunk_facts_resume_under_the_original_binding_and_private_preview_handle() {
    use yichen_contracts::{
        ConversationMediaDownloadBindingV1, TransferObjectRef, VerifiedTransferChunk,
    };
    let root = Fixture::new();
    let bytes = png();
    let media = media(&bytes);
    let (_, mut descriptor, actor) = task(media.clone());
    descriptor.direction = TransferDirection::Download;
    descriptor.sink = TransferObjectRef {
        domain: "conversation.media".into(),
        object_id: "native-only-destination".into(),
        version: media.sha256.clone(),
        binding_generation: 1,
    };
    let binding = ConversationMediaTransferBindingV1::Download {
        binding: ConversationMediaDownloadBindingV1 {
            version: 1,
            scope: PdiRelayScopeV1::Personal {
                workspace_id: "personal".into(),
            },
            conversation_id: "c".repeat(32),
            message_id: "e".repeat(32),
            media_ref: media.clone(),
        },
    };
    let store = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    let stage = store
        .prepare_receiver(
            "receiver-scope",
            "actor",
            &binding,
            &descriptor,
            "native-receiver",
            &actor,
        )
        .unwrap();
    assert!(!store.is_committed(&stage).unwrap());
    let mut offset = 0;
    while offset < descriptor.total_bytes {
        let length = descriptor.chunk_length(offset).unwrap();
        let chunk = &bytes[offset as usize..(offset + u64::from(length)) as usize];
        store.write_chunk(&stage, offset, chunk).unwrap();
        store
            .record_receiver_chunk(
                &stage,
                &VerifiedTransferChunk {
                    offset,
                    length,
                    sha256: sha256(chunk),
                },
            )
            .unwrap();
        offset += u64::from(length);
    }
    let reopened = ConversationMediaSnapshotStore::new(&root.0).unwrap();
    let stage = reopened
        .prepare_receiver(
            "receiver-scope",
            "actor",
            &binding,
            &descriptor,
            "native-receiver",
            &actor,
        )
        .unwrap();
    assert_eq!(
        reopened
            .receiver_chunks(&stage)
            .unwrap()
            .iter()
            .map(|chunk| u64::from(chunk.length))
            .sum::<u64>(),
        media.byte_length
    );
    reopened.commit_upload(&stage, &media.sha256).unwrap();
    let snapshot = reopened
        .verified_snapshot("receiver-scope", &media)
        .unwrap();
    assert_eq!(snapshot.read(0, bytes.len() as u32).unwrap(), bytes);
    let previews = crate::ConversationAttachmentStore::new(
        root.0.join("native-preview"),
        std::sync::Arc::new(yichen_files::ControlledFileRegistry::default()),
    )
    .unwrap();
    let owner = "1".repeat(64);
    let attachment = previews
        .archive_verified_media(&owner, &snapshot, "received.png", None, 10)
        .unwrap();
    let payload = previews
        .materialize_for_sidecar(&owner, std::slice::from_ref(&attachment), 10)
        .unwrap();
    assert_eq!(fs::read(&payload[0].local_path).unwrap(), bytes);
    assert!(!attachment.temporary);
    let lease = previews
        .open_media_snapshot_preview(&owner, snapshot.clone(), 10)
        .unwrap();
    assert_eq!(
        previews
            .preview_metadata(&lease.preview_id, 11)
            .unwrap()
            .size_bytes,
        media.byte_length
    );
    assert_eq!(
        previews
            .read_preview(&lease.preview_id, Some((1, Some(3))), 11)
            .unwrap()
            .bytes,
        bytes[1..4]
    );
    assert!(
        previews
            .release_preview(&"2".repeat(64), &lease.preview_id)
            .is_err()
    );
    previews.release_preview(&owner, &lease.preview_id).unwrap();
    assert!(previews.read_preview(&lease.preview_id, None, 12).is_err());
    assert!(
        reopened
            .verified_snapshot("another-receiver", &media)
            .is_err()
    );
    let completed = completed_task(
        binding,
        descriptor,
        actor,
        "native-receiver",
        "remote-owner",
    );
    assert_eq!(
        reopened.retire_receiver_staging(
            &stage,
            completed.receipt.as_ref().unwrap(),
            "wrong-owner"
        ),
        Err(CoreError::ReceiptMismatch)
    );
    reopened
        .retire_receiver_staging(&stage, completed.receipt.as_ref().unwrap(), "remote-owner")
        .unwrap();
    assert!(reopened.receiver_chunks(&stage).is_err());
    assert_eq!(snapshot.read(0, bytes.len() as u32).unwrap(), bytes);
}
