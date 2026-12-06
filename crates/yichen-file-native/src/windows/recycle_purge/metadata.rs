use super::*;
use windows_sys::Win32::System::SystemServices::{IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK};

const FILE_OPEN_NO_RECALL: u32 = 0x0040_0000;

pub(super) fn check_supported_entry(attributes: u32, tag: u32) -> Result<(), NativeError> {
    if attributes & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0 {
        return Err(NativeError::UnsafeObject);
    }
    let reparse = attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    if reparse != (tag != 0) || (reparse && !matches!(tag, IO_REPARSE_TAG_SYMLINK | IO_REPARSE_TAG_MOUNT_POINT)) {
        return Err(NativeError::UnsafeObject);
    }
    Ok(())
}

pub(super) fn parse_record(bytes: &[u8], offset: usize, volume: u64)
    -> Result<(Option<NativePurgeEntry>, Option<usize>), NativeError> {
    let header_len = offset_of!(FILE_ID_EXTD_DIR_INFO, FileName);
    let header_end = offset.checked_add(header_len).filter(|end| *end <= bytes.len()).ok_or(NativeError::Unavailable)?;
    let mut record = FILE_ID_EXTD_DIR_INFO::default();
    // Copy only the fixed header; the final record need not include structure padding.
    unsafe { std::ptr::copy_nonoverlapping(bytes[offset..header_end].as_ptr(),
        (&mut record as *mut FILE_ID_EXTD_DIR_INFO).cast::<u8>(), header_len); }
    let name_len = record.FileNameLength as usize;
    if name_len == 0 || name_len % 2 != 0 { return Err(NativeError::Unavailable); }
    let name_end = header_end.checked_add(name_len).filter(|end| *end <= bytes.len()).ok_or(NativeError::Unavailable)?;
    let next = if record.NextEntryOffset == 0 { None } else {
        let value = offset.checked_add(record.NextEntryOffset as usize)
            .filter(|next| *next >= name_end && *next < bytes.len() && *next % 8 == 0)
            .ok_or(NativeError::Unavailable)?;
        Some(value)
    };
    let raw: Vec<_> = bytes[header_end..name_end].chunks_exact(2).map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]])).collect();
    let name = OsString::from_wide(&raw);
    if name == "." || name == ".." { return Ok((None, next)); }
    existing_name(&name)?;
    let length = u64::try_from(record.EndOfFile).map_err(|_| NativeError::UnsafeObject)?;
    if volume == 0 || record.FileId.Identifier == [0; 16] || record.CreationTime <= 0 {
        return Err(NativeError::Unavailable);
    }
    Ok((Some(NativePurgeEntry { name, reparse_tag: record.ReparsePointTag, snapshot: ObjectSnapshot {
        identity: ObjectIdentity::WindowsFileId128 { volume, file_id: record.FileId.Identifier },
        directory: record.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0, length,
        creation_time: record.CreationTime, last_write_time: record.LastWriteTime,
        change_time: record.ChangeTime, attributes: record.FileAttributes,
    } }), next))
}

pub(super) fn parse_network_record(bytes: &[u8], offset: usize, volume: u32)
    -> Result<(Option<NativePurgeEntry>, Option<usize>), NativeError> {
    let header_len = offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
    let header_end = checked_record_end(offset, header_len, bytes.len())?;
    let mut record = FILE_ID_BOTH_DIR_INFO::default();
    // BOTH carries the server's real unsigned ID64 bit pattern, never EXT128.
    unsafe { std::ptr::copy_nonoverlapping(bytes[offset..header_end].as_ptr(),
        (&mut record as *mut FILE_ID_BOTH_DIR_INFO).cast::<u8>(), header_len); }
    let name_len = record.FileNameLength as usize;
    if name_len == 0 || name_len % 2 != 0 { return Err(NativeError::Unavailable); }
    let name_end = checked_record_end(header_end, name_len, bytes.len())?;
    let next = if record.NextEntryOffset == 0 { None } else {
        let value = offset.checked_add(record.NextEntryOffset as usize)
            .filter(|next| *next >= name_end && *next < bytes.len() && *next % 8 == 0)
            .ok_or(NativeError::Unavailable)?;
        Some(value)
    };
    let name = OsString::from_wide(&bytes[header_end..name_end].chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]])).collect::<Vec<_>>());
    if name == "." || name == ".." { return Ok((None, next)); }
    existing_name(&name)?;
    if record.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(NativeError::SourceUnsupported);
    }
    check_supported_entry(record.FileAttributes, 0)?;
    let file_index = record.FileId as u64;
    if volume == 0 || file_index == 0 || record.CreationTime <= 0 {
        return Err(NativeError::Unavailable);
    }
    Ok((Some(NativePurgeEntry { name, reparse_tag: 0, snapshot: ObjectSnapshot {
        identity: ObjectIdentity::WindowsFileIndex64 { volume, file_index },
        directory: record.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
        length: u64::try_from(record.EndOfFile).map_err(|_| NativeError::UnsafeObject)?,
        creation_time: record.CreationTime, last_write_time: record.LastWriteTime,
        change_time: record.ChangeTime, attributes: record.FileAttributes,
    } }), next))
}

/// Unlike ordinary file reads this metadata-only boundary accepts a hardlink or
/// the final supported reparse link. It never relaxes the ordinary snapshot API.
pub(super) fn entry_snapshot(file: &File) -> Result<(ObjectSnapshot, u32), NativeError> {
    let mut identity = FILE_ID_INFO::default();
    let mut standard = FILE_STANDARD_INFO::default();
    let mut basic = FILE_BASIC_INFO::default();
    let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Snapshot);
    for (class, pointer, length) in [
        (FileIdInfo, (&mut identity as *mut FILE_ID_INFO).cast(), size_of::<FILE_ID_INFO>()),
        (FileStandardInfo, (&mut standard as *mut FILE_STANDARD_INFO).cast(), size_of::<FILE_STANDARD_INFO>()),
        (FileBasicInfo, (&mut basic as *mut FILE_BASIC_INFO).cast(), size_of::<FILE_BASIC_INFO>()),
        (FileAttributeTagInfo, (&mut tag as *mut FILE_ATTRIBUTE_TAG_INFO).cast(), size_of::<FILE_ATTRIBUTE_TAG_INFO>()),
    ] {
        crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
        if unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), class, pointer, length as u32) } == 0 {
            return Err(NativeError::Unavailable);
        }
    }
    if identity.VolumeSerialNumber == 0 || identity.FileId.Identifier == [0; 16]
        || basic.CreationTime <= 0 || standard.DeletePending || standard.NumberOfLinks == 0
        || tag.FileAttributes != basic.FileAttributes {
        return Err(NativeError::UnsafeObject);
    }
    let snapshot = ObjectSnapshot { identity: ObjectIdentity::WindowsFileId128 {
        volume: identity.VolumeSerialNumber, file_id: identity.FileId.Identifier },
        directory: standard.Directory, length: u64::try_from(standard.EndOfFile).map_err(|_| NativeError::UnsafeObject)?,
        creation_time: basic.CreationTime, last_write_time: basic.LastWriteTime,
        change_time: basic.ChangeTime, attributes: basic.FileAttributes };
    Ok((snapshot, tag.ReparseTag))
}

pub(super) fn entry_snapshot_bound(file: &File, parent: &NativeDirectory)
    -> Result<(ObjectSnapshot, u32), NativeError> {
    if matches!(parent.0.provider, WindowsSourceProvider::WindowsLanmanRedirector { .. }) {
        // Network purge supports only ordinary no-reparse/no-hardlink entities.
        return Ok((snapshot_with_provider(file, parent.0.scheme, &parent.0.provider)?, 0));
    }
    entry_snapshot(file)
}

pub(super) fn open_directory(parent: &NativeDirectory, name: &OsStr) -> Result<NativeDirectory, NativeError> {
    let file = open_entry(parent.handle()?, name, FILE_READ_ATTRIBUTES | SYNCHRONIZE | FILE_LIST_DIRECTORY | FILE_TRAVERSE,
        FILE_SHARE_READ | FILE_SHARE_WRITE, true)?;
    let directory = NativeDirectory::from_file(file, Some(parent.clone()))?;
    check_supported_entry(directory.snapshot()?.attributes, 0)?;
    Ok(directory)
}

pub(super) fn directory_manifest_snapshot(listed: ObjectSnapshot, held: ObjectSnapshot) -> Result<ObjectSnapshot, NativeError> {
    same_directory_entity(held, listed)?;
    // Directory-enumeration EOF and held FileStandardInfo EOF differ. Bind the
    // manifest to the held source before retaining the complete snapshot CAS.
    let comparable = ObjectSnapshot { length: held.length, ..listed };
    if comparable != held { return Err(NativeError::VersionConflict); }
    Ok(held)
}

pub(super) fn open_leaf(parent: HANDLE, name: &OsStr, directory: bool) -> Result<File, NativeError> {
    open_entry(parent, name, FILE_READ_ATTRIBUTES | SYNCHRONIZE | DELETE,
        FILE_SHARE_READ | if directory { FILE_SHARE_WRITE } else { 0 }, false)
}

pub(super) fn verify_retired(parent: &NativeDirectory, name: &OsStr, original: ObjectSnapshot) -> Result<(), NativeError> {
    match open_entry(parent.handle()?, name, FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, false) {
        Err(NativeError::NotFound) => Ok(()),
        Ok(file) => {
            let (replacement, _) = entry_snapshot_bound(&file, parent).map_err(|_| NativeError::EffectUncertain)?;
            if replacement.identity == original.identity && replacement.creation_time == original.creation_time {
                Err(NativeError::EffectUncertain)
            } else { Ok(()) }
        }
        Err(_) => Err(NativeError::EffectUncertain),
    }
}

fn open_entry(parent: HANDLE, name: &OsStr, access: u32, sharing: u32, directory: bool) -> Result<File, NativeError> {
    let mut raw = existing_name(name)?;
    let bytes = u16::try_from(raw.len() * 2).map_err(|_| NativeError::InvalidName)?;
    let mut unicode = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: raw.as_mut_ptr() };
    // The held RootDirectory is already no-follow proved. The final component
    // deliberately opens the link itself rather than rejecting or following it.
    let attrs = OBJECT_ATTRIBUTES { Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent, ObjectName: &mut unicode, Attributes: if directory { OBJ_DONT_REPARSE } else { 0 },
        SecurityDescriptor: null_mut(), SecurityQualityOfService: null_mut() };
    let mut handle = null_mut();
    let mut io = IO_STATUS_BLOCK::default();
    // NO_RECALL metadata opens qualify directory type from the held snapshot;
    // DIRECTORY_FILE's restricted option set does not include NO_RECALL.
    let options = FILE_OPEN_REPARSE_POINT | FILE_OPEN_NO_RECALL | FILE_SYNCHRONOUS_IO_NONALERT;
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Open);
    let status = unsafe { NtCreateFile(&mut handle, access, &attrs, &mut io, null(), FILE_ATTRIBUTE_NORMAL,
        sharing, FILE_OPEN, options, null(), 0) };
    let io_status = unsafe { io.Anonymous.Status };
    if status < 0 || status == STATUS_PENDING || io_status < 0 || handle.is_null() || handle == INVALID_HANDLE_VALUE {
        #[cfg(test)]
        eprintln!("fixture purge metadata open: strict_directory={directory}, access={access:#x}, options={options:#x}, status={status:#x}, io={io_status:#x}");
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE { unsafe { CloseHandle(handle); } }
        return Err(match status {
            STATUS_OBJECT_NAME_NOT_FOUND | STATUS_OBJECT_PATH_NOT_FOUND => NativeError::NotFound,
            STATUS_SHARING_VIOLATION => NativeError::Conflict,
            STATUS_ACCESS_DENIED => NativeError::AccessDenied,
            STATUS_BAD_NETWORK_PATH | STATUS_BAD_NETWORK_NAME | STATUS_NETWORK_NAME_DELETED
                | STATUS_CONNECTION_DISCONNECTED => NativeError::SourceUnavailable,
            STATUS_REPARSE_POINT_ENCOUNTERED | STATUS_REPARSE_POINT_NOT_RESOLVED => NativeError::UnsafeObject,
            _ => NativeError::Unavailable,
        });
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn network_purge_both_records_keep_real_id64_and_refuse_reparse_or_incomplete_evidence() {
        fn record64(attributes: u32, file_index: i64) -> Vec<u8> {
            let name: Vec<_> = "owned.bin".encode_utf16().collect();
            let mut record = FILE_ID_BOTH_DIR_INFO { FileNameLength: (name.len() * 2) as u32,
                FileId: file_index, CreationTime: 1, EndOfFile: 8, FileAttributes: attributes,
                ..Default::default() };
            let prefix = offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
            let mut bytes = vec![0; prefix + name.len() * 2];
            unsafe { std::ptr::copy_nonoverlapping((&mut record as *mut FILE_ID_BOTH_DIR_INFO).cast::<u8>(),
                bytes.as_mut_ptr(), prefix); }
            for (target, value) in bytes[prefix..].chunks_exact_mut(2).zip(name) {
                target.copy_from_slice(&value.to_le_bytes());
            }
            bytes
        }
        let bytes = record64(FILE_ATTRIBUTE_NORMAL, -1);
        let (entry, next) = parse_network_record(&bytes, 0, 7).unwrap();
        assert_eq!(next, None);
        assert_eq!(entry.unwrap().snapshot.identity, ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: u64::MAX });
        for length in [0, 1, bytes.len() - 1] { assert!(parse_network_record(&bytes[..length], 0, 7).is_err()); }
        assert!(parse_network_record(&bytes, usize::MAX, 7).is_err());
        assert!(parse_network_record(&bytes, 0, 0).is_err());
        assert!(parse_network_record(&record64(FILE_ATTRIBUTE_NORMAL, 0), 0, 7).is_err());
        assert_eq!(parse_network_record(&record64(FILE_ATTRIBUTE_REPARSE_POINT, 9), 0, 7),
            Err(NativeError::SourceUnsupported));
    }
    fn record(name: &str) -> Vec<u8> {
        let raw: Vec<_> = name.encode_utf16().collect();
        let mut header = FILE_ID_EXTD_DIR_INFO { FileNameLength: (raw.len() * 2) as u32,
            CreationTime: 1, FileId: FILE_ID_128 { Identifier: [1; 16] }, ..Default::default() };
        let prefix = offset_of!(FILE_ID_EXTD_DIR_INFO, FileName);
        let mut bytes = vec![0; prefix + raw.len() * 2];
        unsafe { std::ptr::copy_nonoverlapping((&mut header as *mut FILE_ID_EXTD_DIR_INFO).cast::<u8>(), bytes.as_mut_ptr(), prefix); }
        for (target, value) in bytes[prefix..].chunks_exact_mut(2).zip(raw) { target.copy_from_slice(&value.to_le_bytes()); }
        bytes
    }
    #[test]
    fn purge_inventory_parsing_checks_bounds_and_keeps_raw_existing_names() {
        let bytes = record("trailing. ");
        assert_eq!(parse_record(&bytes, 0, 1).unwrap().0.unwrap().name, OsString::from("trailing. "));
        assert_eq!(parse_record(&record(".."), 0, 1).unwrap(), (None, None));
        for length in [0, 1, bytes.len() - 1] { assert!(parse_record(&bytes[..length], 0, 1).is_err()); }
        assert!(parse_record(&record("escape\\child"), 0, 1).is_err());
        assert!(parse_record(&bytes, usize::MAX, 1).is_err());
        assert!(parse_record(&bytes, 0, 0).is_err());
        let mut wrong = bytes;
        wrong[..4].copy_from_slice(&4u32.to_le_bytes());
        assert!(parse_record(&wrong, 0, 1).is_err());
    }
    #[test]
    fn purge_link_allowlist_never_includes_cloud_or_opaque_reparse_tags() {
        assert_eq!(check_supported_entry(FILE_ATTRIBUTE_REPARSE_POINT, IO_REPARSE_TAG_SYMLINK), Ok(()));
        assert_eq!(check_supported_entry(FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY, IO_REPARSE_TAG_MOUNT_POINT), Ok(()));
        for (attrs, tag) in [(FILE_ATTRIBUTE_REPARSE_POINT, 0), (0, IO_REPARSE_TAG_SYMLINK),
            (FILE_ATTRIBUTE_REPARSE_POINT, 0x9000_001a), (FILE_ATTRIBUTE_OFFLINE, 0),
            (FILE_ATTRIBUTE_RECALL_ON_OPEN, 0), (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, 0)] {
            assert_eq!(check_supported_entry(attrs, tag), Err(NativeError::UnsafeObject));
        }
    }

    #[test]
    fn directory_manifest_binds_held_length_and_keeps_identity_metadata_and_file_guards() {
        let held = ObjectSnapshot { identity: ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [3; 16] },
            directory: true, length: 4096, creation_time: 10, last_write_time: 11, change_time: 12,
            attributes: FILE_ATTRIBUTE_DIRECTORY };
        let listed = ObjectSnapshot { length: 0, ..held };
        assert_eq!(directory_manifest_snapshot(listed, held), Ok(held));
        let mut changed = Vec::new();
        changed.push(ObjectSnapshot { identity: ObjectIdentity::WindowsFileId128 { volume: 7, file_id: [4; 16] }, ..held });
        changed.push(ObjectSnapshot { identity: ObjectIdentity::WindowsFileId128 { volume: 8, file_id: [3; 16] }, ..held });
        changed.push(ObjectSnapshot { identity: ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: 3 }, ..held });
        changed.push(ObjectSnapshot { creation_time: 13, ..held });
        changed.push(ObjectSnapshot { directory: false, ..held });
        changed.push(ObjectSnapshot { last_write_time: 13, ..held });
        changed.push(ObjectSnapshot { change_time: 13, ..held });
        changed.push(ObjectSnapshot { attributes: FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_HIDDEN, ..held });
        changed.push(ObjectSnapshot { attributes: FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT, ..held });
        for changed in changed { assert!(directory_manifest_snapshot(listed, changed).is_err()); }
        for listed in [ObjectSnapshot { directory: false, ..listed },
            ObjectSnapshot { creation_time: 0, ..listed },
            ObjectSnapshot { attributes: FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT, ..listed }] {
            assert_eq!(directory_manifest_snapshot(listed, held), Err(NativeError::UnsafeObject));
        }
        let file = ObjectSnapshot { directory: false, attributes: FILE_ATTRIBUTE_NORMAL, ..held };
        assert_eq!(directory_manifest_snapshot(ObjectSnapshot { length: 0, ..file }, file), Err(NativeError::UnsafeObject));
    }
}
