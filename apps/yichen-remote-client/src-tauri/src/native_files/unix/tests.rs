use std::{
    ffi::{OsStr, OsString},
    fs,
    os::unix::{
        ffi::OsStringExt,
        fs::{PermissionsExt, symlink},
    },
    path::PathBuf,
};

use super::super::source::HeldSource;
use super::*;
use yichen_transfer::core::{CoreError, TransferSource};

fn fixture() -> PathBuf {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap();
    let root = workspace.join(".validation").join(format!(
        "unix-client-file-{}",
        yichen_interconnect::client::random_hex::<16>().unwrap()
    ));
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let root = root.canonicalize().unwrap();
    assert!(root.starts_with(workspace.join(".validation")));
    root
}

#[test]
fn held_file_never_reads_a_replacement_path_and_detects_changes_or_retirement() {
    let root = fixture();
    let selected = root.join("selected.bin");
    fs::write(&selected, b"original").unwrap();
    let native = NativeFiles::launch(&root, NativeFileConfig).unwrap();
    let mut held = native.open_selected_file(&selected).unwrap();
    let captured = held.snapshot().unwrap();
    let mut source = HeldSource::open(&native, &selected, &"c".repeat(64)).unwrap();
    let described = source.describe().unwrap();
    assert_eq!(described.total_bytes, 8);
    assert_eq!(
        source.read_chunk(&described.object, 0, 8).unwrap(),
        b"original"
    );
    assert_eq!(held.read_range(captured, 0, 8).unwrap(), b"original");
    fs::rename(&selected, root.join("kept-original.bin")).unwrap();
    fs::write(&selected, b"substitute").unwrap();
    match source.read_chunk(&described.object, 0, 8) {
        Ok(bytes) => assert_eq!(bytes, b"original"),
        Err(error) => assert!(matches!(
            error,
            CoreError::Conflict | CoreError::SourceUnavailable
        )),
    }
    match held.read_range(captured, 0, 8) {
        Ok(bytes) => assert_eq!(
            bytes, b"original",
            "the held fd never reads the new same-name file"
        ),
        Err(error) => assert!(matches!(
            error,
            NativeError::VersionConflict | NativeError::UnsafeObject
        )),
    }
    fs::write(root.join("kept-original.bin"), b"changed original bytes").unwrap();
    assert_eq!(source.describe(), Err(CoreError::Conflict));
    assert_eq!(
        held.read_range(captured, 0, 8),
        Err(NativeError::VersionConflict)
    );
    let current = held.snapshot().unwrap();
    native.retire();
    assert_eq!(source.describe(), Err(CoreError::SourceUnavailable));
    assert_eq!(
        held.read_range(current, 0, 8),
        Err(NativeError::Unavailable)
    );
}

#[test]
fn original_receiver_uses_held_parent_and_the_same_staging_fd_for_its_receipt() {
    use super::super::preparation::{ReceiverRequest, prepare};
    use yichen_contracts::{
        AuthenticatedTransferContext, TransferActor, TransferChecksumAlgorithm, TransferDirection,
        TransferEnqueueRequest, TransferReceivedStreamClaims, TransferReceiverCommitAcceptance,
        TransferResourceRequest, TransferResumeState, UnifiedTransferDescriptor,
        UnifiedTransferIdentity, UnifiedTransferState,
    };
    use yichen_transfer::core::{
        AuthorizationGuard, AuthorizationPoint, CommitRequest, TransferSession, TransferSink,
    };

    struct Guard {
        descriptor: UnifiedTransferDescriptor,
        context: AuthenticatedTransferContext,
    }
    impl AuthorizationGuard for Guard {
        fn authorize(
            &self,
            context: &AuthenticatedTransferContext,
            descriptor: &UnifiedTransferDescriptor,
            _: AuthorizationPoint,
        ) -> Result<(), CoreError> {
            if context == &self.context && descriptor == &self.descriptor {
                Ok(())
            } else {
                Err(CoreError::Revoked)
            }
        }
    }

    // The control acceptance is synthetic; this proves only the original native/core adapter.
    let root = fixture();
    let bytes = b"same original finite receiver";
    let selected_parent = root.join("chosen-parent");
    fs::create_dir(&selected_parent).unwrap();
    fs::write(root.join("source.bin"), bytes).unwrap();
    let native = NativeFiles::launch(&root, NativeFileConfig).unwrap();
    let source = HeldSource::open(&native, &root.join("source.bin"), &"c".repeat(64)).unwrap();
    let source_snapshot = source.describe().unwrap();
    let sha256 = yichen_transfer::integrity::sha256(bytes);
    let actor = TransferActor::ServerMember {
        member_id: "fixture-member".into(),
        device_id: "fixture-device".into(),
    };
    let request = ReceiverRequest {
        source_id: "fixture-source",
        actor: &actor,
        storage_owner: "fixture-owner",
        operation_id: "fixture-operation",
        source: Some(&source_snapshot.object),
        published_source: None,
        total_bytes: Some(bytes.len() as u64),
        expected_sha256: Some(&sha256),
    };
    let mut prepared = prepare(&native, request, &selected_parent.join("result.bin")).unwrap();
    let original = prepared.preparation().clone();
    let chunk_bytes = 65_536;
    prepared
        .enqueue_intent(TransferEnqueueRequest {
            operation_id: original.operation_id.clone(),
            chunk_bytes,
            resource: TransferResourceRequest::FileDownload {
                entry_ref: source_snapshot.object.object_id.clone(),
                expected_revision: source_snapshot.object.version.clone(),
                receiver: original.receiver.clone(),
            },
        })
        .unwrap();
    let descriptor = UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity {
            protocol_version: 1,
            source_id: original.source_id.clone(),
            transfer_id: "fixture-task".into(),
            idempotency_key: original.operation_id.clone(),
        },
        direction: TransferDirection::Download,
        source: source_snapshot.object,
        sink: original.receiver.destination.clone(),
        total_bytes: bytes.len() as u64,
        chunk_bytes,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: Some(sha256.clone()),
    };
    let context = AuthenticatedTransferContext {
        source_id: original.source_id.clone(),
        actor: actor.clone(),
        session_binding: "fixture-session".into(),
        connection_epoch: 1,
    };
    let guard = Arc::new(Guard {
        descriptor: descriptor.clone(),
        context: context.clone(),
    });
    let mut sink = prepared
        .bind(descriptor.clone(), context.clone(), guard.clone())
        .unwrap();
    let mut session = TransferSession::restore(
        TransferResumeState {
            descriptor: descriptor.clone(),
            actor,
            staging_id: original.receiver.preparation_id.clone(),
            state: UnifiedTransferState::Admitted,
            verified_chunks: vec![],
            verified_sha256: None,
            expires_at_unix_ms: 100_000,
        },
        descriptor.clone(),
        context.clone(),
        1,
        Default::default(),
        guard.as_ref(),
        &source,
        &mut sink,
    )
    .unwrap();
    session
        .receive_chunk(
            &descriptor.source.version,
            0,
            bytes,
            &sha256,
            1,
            guard.as_ref(),
            &mut sink,
        )
        .unwrap();
    assert_eq!(
        sink.verify_received_and_reserve(&mut session, 1, &source)
            .unwrap(),
        sha256
    );
    sink.record_acceptance(TransferReceiverCommitAcceptance {
        claims: TransferReceivedStreamClaims {
            protocol_version: 1,
            descriptor: descriptor.clone(),
            context: context.clone(),
            ticket_id: "fixture-ticket".into(),
            receiver: original.receiver.clone(),
            sha256: sha256.clone(),
        },
        accepted_revision: 2,
        accepted_at_unix_ms: 1,
    })
    .unwrap();

    let retained_parent = root.join("retained-original-parent");
    fs::rename(&selected_parent, &retained_parent).unwrap();
    fs::create_dir(&selected_parent).unwrap();
    fs::write(selected_parent.join("result.bin"), b"unrelated replacement").unwrap();
    let receipt = sink
        .commit(
            CommitRequest {
                descriptor: &descriptor,
                staging_id: &original.receiver.preparation_id,
                sha256: &sha256,
            },
            &context,
            guard.as_ref(),
        )
        .unwrap();
    assert_eq!(receipt.sha256, sha256);
    assert_eq!(receipt.identity, descriptor.identity);
    assert_eq!(sink.full_body_passes(), 2);
    assert_eq!(fs::read(retained_parent.join("result.bin")).unwrap(), bytes);
    assert_eq!(
        fs::read(selected_parent.join("result.bin")).unwrap(),
        b"unrelated replacement"
    );
}

#[test]
fn held_directory_children_stay_relative_and_preserve_raw_names_without_following_symlinks() {
    let root = fixture();
    let selected = root.join("selected-directory");
    fs::create_dir(&selected).unwrap();
    fs::write(selected.join("source.bin"), b"original").unwrap();
    let raw = OsString::from_vec(vec![b'f', 0xff, b'.', b'b', b'i', b'n']);
    fs::write(selected.join(&raw), b"raw bytes").unwrap();
    let native = NativeFiles::launch(&root, NativeFileConfig).unwrap();
    let directory = native.open_selected_directory(&selected).unwrap();
    fs::rename(&selected, root.join("kept-directory")).unwrap();
    fs::create_dir(&selected).unwrap();
    fs::write(selected.join("source.bin"), b"substitute").unwrap();
    let mut held = directory
        .open_file(OsStr::new("source.bin"), false)
        .unwrap();
    let captured = held.snapshot().unwrap();
    assert_eq!(held.read_range(captured, 0, 8).unwrap(), b"original");
    let (names, more) = directory.list_page(0, 128).unwrap();
    assert!(!more);
    assert!(names.contains(&raw));
    let metadata = directory
        .metadata_batch(std::slice::from_ref(&raw))
        .unwrap();
    assert_eq!(metadata[0].unwrap().length, 9);
    assert!(matches!(
        directory.open_file(OsStr::new("../selected-directory/source.bin"), false),
        Err(NativeError::InvalidName)
    ));
    symlink(
        selected.join("source.bin"),
        root.join("kept-directory").join("linked.bin"),
    )
    .unwrap();
    assert!(matches!(
        directory.open_file(OsStr::new("linked.bin"), false),
        Err(NativeError::UnsafeObject)
    ));
    // Initial explicit user selection has ordinary Unix symlink semantics.
    let mut explicitly_selected = native
        .open_selected_file(&root.join("kept-directory").join("linked.bin"))
        .unwrap();
    let snapshot = explicitly_selected.snapshot().unwrap();
    assert_eq!(
        explicitly_selected.read_range(snapshot, 0, 10).unwrap(),
        b"substitute"
    );
}

#[test]
fn publication_is_atomic_no_replace_and_keeps_the_same_staging_fd() {
    let root = fixture();
    fs::write(root.join("existing.bin"), b"concurrent-user").unwrap();
    let native = NativeFiles::launch(&root, NativeFileConfig).unwrap();
    let parent = native.open_selected_directory(&root).unwrap();
    let private = parent.create_private_directory("owned-stage").unwrap();
    let mut stage = private.create_staging("content.bin").unwrap();
    stage.write_range(0, b"owned bytes").unwrap();
    let before = stage.snapshot().unwrap();
    assert_eq!(
        stage.rename_to(&parent, "existing.bin"),
        Err(NativeError::Conflict)
    );
    assert_eq!(
        fs::read(root.join("existing.bin")).unwrap(),
        b"concurrent-user"
    );
    assert_eq!(stage.read_range(before, 0, 11).unwrap(), b"owned bytes");
    let published = stage.rename_to(&parent, "published.bin").unwrap();
    assert_eq!(published.identity, before.identity);
    assert_eq!(stage.read_range(published, 0, 11).unwrap(), b"owned bytes");
    assert_eq!(
        fs::read(root.join("published.bin")).unwrap(),
        b"owned bytes"
    );
    assert!(!root.join("owned-stage/content.bin").exists());
}

#[test]
fn snapshot_detects_permission_revocation_even_when_an_old_fd_can_still_read() {
    let root = fixture();
    let path = root.join("source.bin");
    fs::write(&path, b"original").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let native = NativeFiles::launch(&root, NativeFileConfig).unwrap();
    let mut held = native.open_selected_file(&path).unwrap();
    let snapshot = held.snapshot().unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(
        held.read_range(snapshot, 0, 8),
        Err(NativeError::VersionConflict)
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn a_live_profile_without_birth_is_valid_but_never_cold_reopen_evidence() {
    let root = fixture();
    fs::write(root.join("source.bin"), b"live").unwrap();
    let native = NativeFiles::launch(&root, NativeFileConfig).unwrap();
    let mut file = native.open_selected_file(&root.join("source.bin")).unwrap();
    let snapshot = file.snapshot().unwrap();
    assert_eq!(file.read_range(snapshot, 0, 4).unwrap(), b"live");
    let mut no_birth = snapshot.identity;
    no_birth.birth = None;
    assert!(no_birth.validate().is_ok());
    assert_eq!(
        no_birth.require_cold_reopen(),
        Err(NativeError::UnsupportedIdentityProfile)
    );
    // This is a capability-profile check, not a claim that this fixture FS lacks birth.
    let bytes = serde_json::to_vec(&no_birth).unwrap();
    assert_eq!(serde_json::from_slice::<Entity>(&bytes).unwrap(), no_birth);
    assert!(serde_json::from_slice::<Entity>(br#"{"volume":1,"id":[1],"birth":1}"#).is_err());
}

#[test]
fn native_locators_remain_raw_bytes_and_unfulfilled_save_is_not_advertised() {
    use super::super::platform;
    let path = PathBuf::from(OsString::from_vec(b"/owned-\xff/selected.bin".to_vec()));
    let locator = platform::encode_path(&path).unwrap();
    assert_eq!(locator, b"/owned-\xff/selected.bin");
    assert_eq!(platform::decode_path(&locator).unwrap(), path);
    assert!(platform::decode_path(&b"relative/path".to_vec()).is_err());
    assert!(platform::validate_new_name("ordinary:unix-name.bin").is_ok());
    assert!(platform::validate_new_name("../not-a-single-name").is_err());
    assert!(!platform::local_save_ready());
    let files = crate::component_file_assets::ComponentFileAssets::default();
    assert_eq!(files.local_bound_tool_ids().len(), 5);
    assert!(
        !files
            .local_bound_tool_ids()
            .contains(&yichen_standard_tools::SYSTEM_FILE_PICKER_SAVE_TOOL_ID)
    );
}

#[test]
fn native_domain_lock_lives_as_long_as_real_caps_and_records_are_owner_only() {
    let root = fixture();
    fs::write(root.join("source.bin"), b"live").unwrap();
    let native = NativeFiles::launch(&root, NativeFileConfig).unwrap();
    assert_eq!(
        fs::metadata(root.join(RECORD_DIRECTORY))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(matches!(
        NativeFiles::launch(&root, NativeFileConfig),
        Err(NativeError::Conflict)
    ));
    let held = native.open_selected_file(&root.join("source.bin")).unwrap();
    let record = native.create_record(&"a".repeat(64)).unwrap();
    assert_eq!(RecordStorage::length(&record).unwrap(), 0);
    assert_eq!(
        fs::metadata(
            root.join(RECORD_DIRECTORY)
                .join(format!("{}.record", "a".repeat(64)))
        )
        .unwrap()
        .permissions()
        .mode()
            & 0o777,
        0o600
    );
    drop(record);
    drop(native);
    assert!(matches!(
        NativeFiles::launch(&root, NativeFileConfig),
        Err(NativeError::Conflict)
    ));
    drop(held);
    let reopened = NativeFiles::launch(&root, NativeFileConfig).unwrap();
    assert!(reopened.available());
}

#[test]
fn userdata_parent_is_fixed_private_owner_isolated_and_never_creates_on_reopen() {
    let root = fixture();
    let native = NativeFiles::launch(&root, NativeFileConfig).unwrap();
    let owner = "fixture-native-owner";
    let userdata_name = format!("userdata-result-{:x}", Sha256::digest(
        serde_json::to_vec(&("yichen.remote-client.userdata-result.v1", owner)).unwrap()));
    let appearance_name = format!("appearance-cache-{:x}", Sha256::digest(
        serde_json::to_vec(&("yichen.remote-client.appearance-cache.v1", owner)).unwrap()));
    assert!(matches!(native.userdata_parent(owner, false), Err(NativeError::NotFound)));
    assert!(!root.join(&userdata_name).exists());
    assert!(matches!(native.userdata_parent("", true), Err(NativeError::InvalidName)));
    assert!(matches!(native.userdata_parent(&"x".repeat(257), true), Err(NativeError::InvalidName)));

    let (parent, private, path) = native.userdata_parent(owner, true).unwrap();
    let captured = parent.snapshot().unwrap().identity;
    assert_eq!(path, root.join(&userdata_name));
    assert_eq!(private.snapshot().unwrap().identity, captured);
    assert!(Arc::ptr_eq(parent.domain(), native.root.domain()));
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o700);
    let mut file = private.create_staging("fixture-result.body").unwrap();
    file.write_range(0, b"owner-specific result").unwrap();
    let (reopened, reopened_private, reopened_path) = native.userdata_parent(owner, false).unwrap();
    assert_eq!(reopened_path, path);
    assert_eq!(reopened.snapshot().unwrap().identity, captured);
    assert_eq!(reopened_private.snapshot().unwrap().identity, captured);
    let mut reader = reopened.open_file(OsStr::new("fixture-result.body"), false).unwrap();
    let snapshot = reader.snapshot().unwrap();
    assert_eq!(reader.read_range(snapshot, 0, 21).unwrap(), b"owner-specific result");

    assert!(matches!(native.userdata_parent("another-owner", false), Err(NativeError::NotFound)));
    let (other, _, other_path) = native.userdata_parent("another-owner", true).unwrap();
    assert_ne!(other_path, path);
    assert_ne!(other.snapshot().unwrap().identity, captured);
    assert!(matches!(other.open_file(OsStr::new("fixture-result.body"), false), Err(NativeError::NotFound)));
    assert!(matches!(native.cache_parent(owner, false), Err(NativeError::NotFound)));
    assert!(!root.join(&appearance_name).exists());
    let (appearance, appearance_private, appearance_path) = native.cache_parent(owner, true).unwrap();
    assert_eq!(appearance_path, root.join(appearance_name));
    assert_ne!(appearance_path, path);
    assert_ne!(appearance.snapshot().unwrap().identity, captured);
    assert_eq!(appearance.snapshot().unwrap().identity, appearance_private.snapshot().unwrap().identity);
    assert!(matches!(native.create_cache_parent(owner), Err(NativeError::Conflict)));
}

#[test]
fn live_owned_consumption_retains_the_exact_fd_without_birth_and_removes_only_that_owned_file() {
    handles::without_birth_observation(|| {
        // This masks only optional birth observation, not fd identity or OS metadata.
        let root = fixture();
        let native = NativeFiles::launch(&root, NativeFileConfig).unwrap();
        let (parent, private, path) = native.userdata_parent("fixture-owner", true).unwrap();
        let stage_parent = parent.create_private_directory("owned-staging").unwrap();
        let mut file = stage_parent.create_staging("content.bin").unwrap();
        let bytes: Vec<_> = (0..32_783).map(|index| (index % 251) as u8).collect();
        file.write_range(0, &bytes).unwrap();
        let original_fd = file.fixture_raw_fd();
        let expected = file.rename_to(&parent, "result.body").unwrap();
        assert!(expected.identity.birth.is_none());
        assert_eq!(file.read_range(expected, 0, 32_768).unwrap(), bytes[..32_768]);
        assert_eq!(file.read_range(expected, 32_768, 15).unwrap(), bytes[32_768..]);
        assert!(matches!(
            private.open_owned_staging(
                OsStr::new("result.body"),
                expected.identity,
                bytes.len() as u64,
            ),
            Err(NativeError::UnsupportedIdentityProfile)
        ));
        // The publication link holds the plain parent fd; the private cap is another fd.
        let mut owned = private
            .consume_live_owned_staging(
                OsStr::new("result.body"),
                file,
                expected,
                bytes.len() as u64,
            )
            .unwrap();
        assert_eq!(owned.fixture_raw_fd(), original_fd);
        assert_eq!(owned.snapshot().unwrap(), expected);
        owned.remove_owned().unwrap();
        assert!(!path.join("result.body").exists());
        assert_eq!(owned.snapshot(), Err(NativeError::UnsafeObject));
    });
}

#[test]
fn live_owned_consumption_rejects_a_same_named_replacement_without_returning_the_old_file() {
    handles::without_birth_observation(|| {
        let root = fixture();
        let native = NativeFiles::launch(&root, NativeFileConfig).unwrap();
        let (_, private, path) = native.userdata_parent("fixture-owner", true).unwrap();
        let mut file = private.create_staging("result.body").unwrap();
        file.write_range(0, b"original").unwrap();
        fs::rename(path.join("result.body"), path.join("kept-original.body")).unwrap();
        let mut replacement = private.create_staging("result.body").unwrap();
        replacement.write_range(0, b"replacement").unwrap();
        // Even a current snapshot of the original fd cannot authorize the new same-name entry.
        let expected = file.snapshot().unwrap();
        assert!(expected.identity.birth.is_none());
        assert!(matches!(
            private.consume_live_owned_staging(OsStr::new("result.body"), file, expected, 32_768),
            Err(NativeError::VersionConflict)
        ));
        assert_eq!(fs::read(path.join("result.body")).unwrap(), b"replacement");
        assert_eq!(fs::read(path.join("kept-original.body")).unwrap(), b"original");
    });
}

#[test]
fn live_owned_consumption_keeps_original_remove_primitive_closed_against_a_later_replacement() {
    handles::without_birth_observation(|| {
        let root = fixture();
        let native = NativeFiles::launch(&root, NativeFileConfig).unwrap();
        let (_, private, path) = native.userdata_parent("fixture-owner", true).unwrap();
        let mut file = private.create_staging("result.body").unwrap();
        file.write_range(0, b"original").unwrap();
        let expected = file.snapshot().unwrap();
        assert!(expected.identity.birth.is_none());
        let mut owned = private
            .consume_live_owned_staging(OsStr::new("result.body"), file, expected, 32_768)
            .unwrap();
        fs::rename(path.join("result.body"), path.join("kept-original.body")).unwrap();
        let mut replacement = private.create_staging("result.body").unwrap();
        replacement.write_range(0, b"replacement").unwrap();
        assert_eq!(owned.remove_owned(), Err(NativeError::VersionConflict));
        assert_eq!(fs::read(path.join("result.body")).unwrap(), b"replacement");
        assert_eq!(fs::read(path.join("kept-original.body")).unwrap(), b"original");
    });
}

#[test]
fn live_owned_consumption_rejects_generic_file_origin_parent_domain_name_snapshot_and_size_mismatches() {
    let root = fixture();
    let native = NativeFiles::launch(&root, NativeFileConfig).unwrap();
    let (parent, private, path) = native.userdata_parent("fixture-owner", true).unwrap();
    let mut created = private.create_staging("ordinary.body").unwrap();
    created.write_range(0, b"ordinary").unwrap();
    drop(created);
    let ordinary = parent.open_file(OsStr::new("ordinary.body"), true).unwrap();
    let expected = ordinary.snapshot().unwrap();
    assert!(matches!(
        private.consume_live_owned_staging(OsStr::new("ordinary.body"), ordinary, expected, 32_768),
        Err(NativeError::AccessDenied)
    ));

    let make = |name| {
        let mut file = private.create_staging(name).unwrap();
        file.write_range(0, b"owned").unwrap();
        let expected = file.snapshot().unwrap();
        (file, expected)
    };
    let (file, expected) = make("wrong-name.body");
    assert!(matches!(
        private.consume_live_owned_staging(OsStr::new("ordinary.body"), file, expected, 32_768),
        Err(NativeError::AccessDenied)
    ));
    let (_, other_private, _) = native.userdata_parent("other-owner", true).unwrap();
    let (file, expected) = make("wrong-parent.body");
    assert!(matches!(
        other_private.consume_live_owned_staging(
            OsStr::new("wrong-parent.body"),
            file,
            expected,
            32_768,
        ),
        Err(NativeError::VersionConflict)
    ));
    let other_root = fixture();
    let other_native = NativeFiles::launch(&other_root, NativeFileConfig).unwrap();
    let (_, foreign_private, _) = other_native.userdata_parent("fixture-owner", true).unwrap();
    let (file, expected) = make("wrong-domain.body");
    assert!(matches!(
        foreign_private.consume_live_owned_staging(
            OsStr::new("wrong-domain.body"),
            file,
            expected,
            32_768,
        ),
        Err(NativeError::AccessDenied)
    ));
    let (mut file, expected) = make("changed.body");
    file.write_range(0, b"changed").unwrap();
    assert!(matches!(
        private.consume_live_owned_staging(OsStr::new("changed.body"), file, expected, 32_768),
        Err(NativeError::VersionConflict)
    ));
    let (file, expected) = make("oversize.body");
    assert!(matches!(
        private.consume_live_owned_staging(OsStr::new("oversize.body"), file, expected, 4),
        Err(NativeError::LimitExceeded)
    ));
    let (file, expected) = make("revoked.body");
    fs::set_permissions(path.join("revoked.body"), fs::Permissions::from_mode(0o000)).unwrap();
    assert!(matches!(
        private.consume_live_owned_staging(OsStr::new("revoked.body"), file, expected, 32_768),
        Err(NativeError::AccessDenied)
    ));
    fs::set_permissions(path.join("revoked.body"), fs::Permissions::from_mode(0o600)).unwrap();
    let (file, expected) = make("aliased.body");
    fs::hard_link(path.join("aliased.body"), path.join("owned-alias.body")).unwrap();
    assert!(matches!(
        private.consume_live_owned_staging(OsStr::new("aliased.body"), file, expected, 32_768),
        Err(NativeError::AccessDenied)
    ));
    assert_eq!(fs::read(path.join("ordinary.body")).unwrap(), b"ordinary");
    assert_eq!(fs::read(path.join("wrong-parent.body")).unwrap(), b"owned");
    assert_eq!(fs::read(path.join("wrong-domain.body")).unwrap(), b"owned");
}

#[test]
fn the_optional_birth_observation_mask_restores_after_unwind() {
    let root = fixture();
    let native = NativeFiles::launch(&root, NativeFileConfig).unwrap();
    let (_, private, _) = native.userdata_parent("fixture-owner", true).unwrap();
    let file = private.create_staging("mask-restoration.body").unwrap();
    let before = file.snapshot().unwrap();
    let result = std::panic::catch_unwind(|| {
        handles::without_birth_observation(|| {
            panic!("controlled fixture unwind");
        })
    });
    assert!(result.is_err());
    assert_eq!(file.snapshot().unwrap(), before);
}
