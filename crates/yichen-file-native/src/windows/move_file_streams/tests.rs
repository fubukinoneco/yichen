use super::*;

fn manifest() -> MoveFileMetadata {
    MoveFileMetadata { source: ObjectSnapshot {
        identity: ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [3; 16] },
        directory: false, length: 3, creation_time: 10, last_write_time: 11,
        change_time: 12, attributes: FILE_ATTRIBUTE_ARCHIVE },
        last_access_time: 13, total_bytes: 9, extended_attributes: Vec::new(),
        streams: vec![MoveFileStream { name_utf16: Vec::new(), offset: 0, length: 3 },
            MoveFileStream { name_utf16: ":empty:$DATA".encode_utf16().collect(), offset: 3, length: 0 },
            MoveFileStream { name_utf16: ":note:$DATA".encode_utf16().collect(), offset: 3, length: 6 }] }
}

#[test]
fn one_canonical_chunk_can_cross_default_and_ads_without_a_second_task() {
    let metadata = manifest();
    assert_eq!(aggregate_ranges(&metadata, 1, 5).unwrap(), vec![
        AggregateRange { stream: 0, stream_offset: 1, buffer_offset: 0, length: 2 },
        AggregateRange { stream: 2, stream_offset: 0, buffer_offset: 2, length: 3 },
    ]);
    assert_eq!(aggregate_ranges(&metadata, 3, 6).unwrap(), vec![
        AggregateRange { stream: 2, stream_offset: 0, buffer_offset: 0, length: 6 },
    ]);
    assert!(aggregate_ranges(&metadata, 9, 0).unwrap().is_empty());
    assert_eq!(aggregate_ranges(&metadata, 9, 1), Err(NativeError::LimitExceeded));
    assert_eq!(aggregate_ranges(&metadata, u64::MAX, 1), Err(NativeError::LimitExceeded));
    assert_eq!(aggregate_ranges(&metadata, 0, 1_048_577), Err(NativeError::LimitExceeded));
}

#[test]
fn aggregate_mapping_rejects_a_gap_in_the_native_manifest() {
    let mut metadata = manifest(); metadata.streams[2].offset += 1;
    assert_eq!(aggregate_ranges(&metadata, 3, 1), Err(NativeError::UnsafeObject));
    assert_eq!(require_digest([1; 32], [2; 32]), Err(NativeError::VersionConflict));
}

#[test]
fn relative_ads_name_is_sealed_to_the_held_file_component() {
    let base: Vec<_> = "body.bin".encode_utf16().collect();
    let stream: Vec<_> = ":note:$DATA".encode_utf16().collect();
    assert_eq!(relative_stream_name(&base, &stream).unwrap(), "body.bin:note:$DATA".encode_utf16().collect::<Vec<_>>());
    assert_eq!(relative_stream_name(&base, &[]).unwrap(), base);
    for name in [":../note:$DATA", ":note:other:$DATA", ":\\other:$DATA", ":note:$INDEX_ALLOCATION"] {
        assert!(relative_stream_name(&base, &name.encode_utf16().collect::<Vec<_>>()).is_err());
    }
}

fn fixture() -> (PathBuf, NativeDirectory, NativePrivateDirectory) {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
    let base = workspace.join(".validation/cross-volume-file-20261010");
    std::fs::create_dir_all(&base).unwrap();
    let path = base.join(format!("native-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir(&path).unwrap();
    assert_eq!(path.parent(), Some(base.as_path()));
    let root = NativeDirectory::open_trusted(&path).unwrap();
    let private = root.create_private_directory(".yichen-private-move-test").unwrap();
    (path, root, private)
}

#[test]
fn held_aggregate_ads_ea_basic_metadata_publication_and_original_recycle() {
    use sha2::{Digest, Sha256};
    let (path, root, private) = fixture();
    let default: Vec<_> = (0..67).map(|index| index as u8).collect();
    let ads: Vec<_> = (0..4097).map(|index| (index * 3) as u8).collect();
    let mut original = root.create_file("source.bin").unwrap();
    original.write_range(0, &default).unwrap();
    let mut named = nt_open_with_access(Some(root.handle().unwrap()),
        &"source.bin:note:$DATA".encode_utf16().collect::<Vec<_>>(), FILE_CREATE, false,
        FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_DELETE, null_mut()).unwrap();
    named.write_all(&ads).unwrap(); named.sync_all().unwrap();
    let metadata_file = nt_open_with_access(Some(root.handle().unwrap()),
        &"source.bin".encode_utf16().collect::<Vec<_>>(), FILE_OPEN, false,
        FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | FILE_READ_EA | FILE_WRITE_EA | READ_CONTROL | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, null_mut()).unwrap();
    apply_eas(&metadata_file, &[MoveFileExtendedAttribute { flags: 0x80,
        name: b"YICHEN.TEST".to_vec(), value: b"original-ea\0\x01".to_vec() }]).unwrap();
    drop(named); drop(original);
    let mut seeded = read_metadata(&metadata_file, root.0.scheme, 65536).unwrap();
    seeded.source.creation_time = 132_537_600_000_000_000;
    seeded.source.last_write_time = 132_537_600_000_000_020;
    seeded.source.attributes = FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_HIDDEN;
    seeded.last_access_time = 132_537_600_000_000_010;
    apply_basic(&metadata_file, &seeded).unwrap();
    let expected = snapshot_with_scheme(&metadata_file, root.0.scheme).unwrap();
    drop(metadata_file);

    let mut source = root.open_move_file_source(OsStr::new("source.bin"), expected, 65536).unwrap();
    let metadata = source.metadata().unwrap();
    assert_eq!(metadata.total_bytes, 67 + 4097);
    assert_eq!(metadata.extended_attributes[0].flags, 0x80);
    let digest = metadata.digest().unwrap();
    let body = source.read_range(digest, 0, metadata.total_bytes as u32).unwrap();
    assert_eq!(&body[..67], default.as_slice());
    assert_eq!(&body[67..], ads.as_slice());
    let staging = private.create_staging("incoming-1").unwrap();
    let original_stage = staging.snapshot().unwrap();
    let mut staging = private.prepare_move_file_stage(OsStr::new("incoming-1"), staging,
        original_stage, metadata.clone(), 65536).unwrap();
    staging.write_range(digest, 0, &body).unwrap();
    assert_eq!(Sha256::digest(staging.read_range(digest, 0, body.len() as u32).unwrap()), Sha256::digest(&body));
    let ready = staging.apply_metadata(digest).unwrap();
    let proof = ready.metadata_proof();
    assert_eq!(proof.before.identity, original_stage.identity);
    assert_eq!(proof.before.creation_time, original_stage.creation_time);
    assert_eq!(proof.after.identity, original_stage.identity);
    assert_eq!(proof.after.creation_time, expected.creation_time);
    drop(ready);
    let ready = private.reopen_move_file_publication_ready(OsStr::new("incoming-1"), proof,
        metadata.clone(), 65536).unwrap();
    let published = ready.publish(&root, "destination.bin", digest).unwrap();
    assert_eq!(published.metadata_check, MoveFileMetadataCheck::Matched);
    assert_ne!(published.publication.snapshot.identity, expected.identity);
    let mut destination = root.open_move_file_source(OsStr::new("destination.bin"),
        published.publication.snapshot, 65536).unwrap();
    let destination_metadata = destination.metadata().unwrap();
    assert!(metadata.same_destination_metadata(&destination_metadata));
    assert_eq!(destination.read_range(destination_metadata.digest().unwrap(), 0, body.len() as u32).unwrap(), body);
    drop(destination);
    let retired = source.retire_to(&private, "recycled-1", digest).unwrap();
    assert_eq!(retired.metadata_check, MoveFileMetadataCheck::Matched);
    assert_eq!(retired.recycled.identity, expected.identity);
    assert_eq!(retired.recycled.creation_time, expected.creation_time);
    assert!(!path.join("source.bin").exists());
    assert!(path.join(".yichen-private-move-test/recycled-1").exists());
    let mut later = root.create_file("later.bin").unwrap();
    later.write_range(0, b"later-healthy").unwrap();
    drop(later);

    let staging = private.create_staging("incoming-conflict").unwrap();
    let original_stage = staging.snapshot().unwrap();
    let mut staging = private.prepare_move_file_stage(OsStr::new("incoming-conflict"), staging,
        original_stage, metadata, 65536).unwrap();
    staging.write_range(digest, 0, &body).unwrap();
    assert_eq!(staging.read_range(digest, 0, body.len() as u32).unwrap(), body);
    let ready = staging.apply_metadata(digest).unwrap();
    assert_eq!(ready.publish(&root, "destination.bin", digest), Err(NativeError::Conflict));
    assert_eq!(std::fs::read(path.join("destination.bin")).unwrap(), default);
    assert!(path.join(".yichen-private-move-test/incoming-conflict").exists());
}

#[cfg(feature = "read-diagnostics")]
#[test]
fn source_hardlink_refusal_has_no_data_read_or_directory_enumeration() {
    let (path, root, _private) = fixture();
    let mut original = root.create_file("hardlink-source.bin").unwrap();
    original.write_range(0, b"unchanged").unwrap();
    let expected = original.snapshot().unwrap(); drop(original);
    std::fs::hard_link(path.join("hardlink-source.bin"), path.join("hardlink-alias.bin")).unwrap();
    let (result, observed) = crate::observe_native_reads(||
        root.open_move_file_source(OsStr::new("hardlink-source.bin"), expected, 65536));
    assert!(matches!(result, Err(NativeError::UnsafeObject)));
    assert_eq!(observed.data_read_requests, 0);
    assert_eq!(observed.enumeration_api_requests, 0);
    assert_eq!(std::fs::read(path.join("hardlink-alias.bin")).unwrap(), b"unchanged");
}
