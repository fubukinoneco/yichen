use super::*;

fn source(length: u64) -> ObjectSnapshot {
    ObjectSnapshot { identity: ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [3; 16] },
        directory: false, length, creation_time: 10, last_write_time: 11, change_time: 12,
        attributes: FILE_ATTRIBUTE_ARCHIVE }
}

fn manifest() -> MoveFileMetadata {
    MoveFileMetadata { source: source(3), last_access_time: 13, total_bytes: 5,
        streams: vec![MoveFileStream { name_utf16: Vec::new(), offset: 0, length: 3 },
            MoveFileStream { name_utf16: ":note:$DATA".encode_utf16().collect(), offset: 3, length: 2 }],
        extended_attributes: vec![MoveFileExtendedAttribute { flags: 0x80,
            name: b"YICHEN.TEST".to_vec(), value: b"original-ea".to_vec() }] }
}

fn stream_records(records: &[(&str, i64)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (index, (name, size)) in records.iter().enumerate() {
        let name: Vec<_> = name.encode_utf16().collect();
        let length = name.len() * 2;
        let record = 24 + length;
        let aligned = (record + 7) & !7;
        bytes.extend_from_slice(&(if index + 1 == records.len() { 0 } else { aligned as u32 }).to_le_bytes());
        bytes.extend_from_slice(&(length as u32).to_le_bytes());
        bytes.extend_from_slice(&size.to_le_bytes());
        bytes.extend_from_slice(&size.to_le_bytes());
        for unit in name { bytes.extend_from_slice(&unit.to_le_bytes()); }
        if index + 1 != records.len() { bytes.resize(bytes.len() + aligned - record, 0); }
    }
    bytes
}

#[test]
fn stream_records_keep_default_and_exact_named_layout() {
    let streams = parse_streams(&stream_records(&[("::$DATA", 3), (":note:$DATA", 2)])).unwrap();
    assert!(streams[0].name_utf16.is_empty());
    assert_eq!(streams[0].length, 3);
    assert_eq!(streams[1].name_utf16, ":note:$DATA".encode_utf16().collect::<Vec<_>>());
    assert_eq!(streams[1].length, 2);
    let empty = parse_streams(&stream_records(&[("::$DATA", 0)])).unwrap();
    assert_eq!(empty.len(), 1);
    assert!(empty[0].name_utf16.is_empty());
    assert_eq!(empty[0].length, 0);
}

#[test]
fn stream_parser_rejects_partial_offsets_negative_sizes_and_other_stream_types() {
    let valid = stream_records(&[("::$DATA", 3), (":note:$DATA", 2)]);
    for change in 0..5 {
        let mut bytes = valid.clone();
        match change {
            0 => bytes[0..4].copy_from_slice(&1u32.to_le_bytes()),
            1 => bytes[4..8].copy_from_slice(&3u32.to_le_bytes()),
            2 => bytes[8..16].copy_from_slice(&(-1i64).to_le_bytes()),
            3 => { bytes.truncate(25); }
            _ => bytes[16..24].copy_from_slice(&(-1i64).to_le_bytes()),
        }
        assert!(parse_streams(&bytes).is_err(), "change {change}");
    }
    for name in [":note:$INDEX_ALLOCATION", ":../note:$DATA", ":note:more:$DATA", ":\\other:$DATA"] {
        assert!(parse_streams(&stream_records(&[(name, 1)])).is_err(), "{name}");
    }
}

#[test]
fn ea_roundtrip_keeps_flags_names_values_and_alignment() {
    let attributes = vec![MoveFileExtendedAttribute { flags: 0, name: b"A".to_vec(), value: vec![1] },
        MoveFileExtendedAttribute { flags: 0x80, name: b"SECOND".to_vec(), value: vec![0, 1, 255, 3] }];
    let bytes = encode_eas(&attributes).unwrap();
    assert_eq!(u32::from_le_bytes(bytes[..4].try_into().unwrap()) % 4, 0);
    assert_eq!(parse_eas(&bytes).unwrap(), attributes);
    for change in 0..5 {
        let mut invalid = bytes.clone();
        match change {
            0 => invalid[..4].copy_from_slice(&1u32.to_le_bytes()),
            1 => invalid[4] = 1,
            2 => invalid[5] = 255,
            3 => invalid[9] = 1,
            _ => invalid.truncate(8),
        }
        assert!(parse_eas(&invalid).is_err(), "change {change}");
    }
}

#[test]
fn digest_binds_initial_access_full_snapshot_ea_and_stream_layout() {
    let metadata = manifest();
    let digest = metadata.digest().unwrap();
    for change in 0..5 {
        let mut changed = metadata.clone();
        match change {
            0 => changed.last_access_time += 1,
            1 => changed.source.change_time += 1,
            2 => changed.extended_attributes[0].value[0] ^= 1,
            3 => changed.streams[1].name_utf16 = ":other:$DATA".encode_utf16().collect(),
            _ => { changed.streams[1].length += 1; changed.total_bytes += 1; }
        }
        assert_ne!(changed.digest().unwrap(), digest, "change {change}");
    }
}

#[test]
fn source_reads_do_not_renew_initial_access_or_erase_namespace_versions() {
    let metadata = manifest();
    let mut current = metadata.clone();
    current.last_access_time += 1;
    assert!(metadata.same_source_metadata(&current, false));
    current.source.change_time += 1;
    assert!(!metadata.same_source_metadata(&current, false));
    assert!(metadata.same_source_metadata(&current, true));
    assert!(!metadata.same_destination_metadata(&current));
    current = metadata.clone();
    current.source.identity = ObjectIdentity::WindowsFileId128 { volume: 9, file_id: [4; 16] };
    current.source.change_time += 1;
    assert!(metadata.same_destination_metadata(&current));
    current.extended_attributes[0].value.push(1);
    assert!(!metadata.same_destination_metadata(&current));
}

#[test]
fn unsupported_profiles_duplicate_streams_and_overflow_refuse_before_body() {
    let metadata = manifest();
    metadata.validate(5).unwrap();
    assert_eq!(metadata.validate(4), Err(NativeError::LimitExceeded));
    for attribute in [FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_SPARSE_FILE,
        FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_UNPINNED] {
        let mut changed = metadata.clone(); changed.source.attributes |= attribute;
        assert!(changed.validate(5).is_err());
    }
    // The held BasicInfo flag is EA, not the enumeration-only recall alias.
    let mut with_ea = metadata.clone();
    with_ea.source.attributes |= FILE_ATTRIBUTE_EA;
    with_ea.validate(5).unwrap();
    with_ea.source.attributes = FILE_ATTRIBUTE_NORMAL | FILE_ATTRIBUTE_EA;
    with_ea.validate(5).unwrap();
    let mut changed = metadata.clone();
    changed.streams.push(MoveFileStream { name_utf16: ":NOTE:$DATA".encode_utf16().collect(), offset: 5, length: 0 });
    changed.streams.sort_by(|left, right| left.name_utf16.cmp(&right.name_utf16));
    let mut offset = 0;
    for stream in &mut changed.streams { stream.offset = offset; offset += stream.length; }
    assert!(changed.validate(5).is_err());
    let mut changed = metadata.clone(); changed.extended_attributes.push(changed.extended_attributes[0].clone());
    assert!(changed.validate(5).is_err());
    let mut changed = metadata; changed.streams[1].length = u64::MAX;
    assert!(changed.validate(u64::MAX).is_err());
}
