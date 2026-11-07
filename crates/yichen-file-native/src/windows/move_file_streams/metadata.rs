use super::*;
use sha2::{Digest, Sha256};
use windows_sys::Wdk::Storage::FileSystem::{
    FileEaInformation, FileStreamInformation, NtQueryEaFile, NtQueryInformationFile, NtSetEaFile,
};

pub const MOVE_FILE_METADATA_MAX_BYTES: usize = 131_072;
pub const MOVE_FILE_STREAM_MAX_COUNT: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveFileStream {
    /// Empty is the default stream; named streams retain the kernel suffix.
    pub name_utf16: Vec<u16>,
    pub offset: u64,
    pub length: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveFileExtendedAttribute {
    pub flags: u8,
    pub name: Vec<u8>,
    pub value: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveFileMetadata {
    pub source: ObjectSnapshot,
    pub last_access_time: i64,
    pub streams: Vec<MoveFileStream>,
    pub extended_attributes: Vec<MoveFileExtendedAttribute>,
    pub total_bytes: u64,
}

impl MoveFileMetadata {
    pub fn digest(&self) -> Result<[u8; 32], NativeError> {
        self.validate(self.total_bytes)?;
        let (volume, identity) = self.source.identity.id128_parts()
            .ok_or(NativeError::UnsupportedIdentityProfile)?;
        let mut digest = Sha256::new();
        digest.update(b"yichen.cross-volume-file.metadata.v1\0");
        digest.update(volume.to_le_bytes());
        digest.update(identity);
        digest.update(self.source.length.to_le_bytes());
        digest.update(self.source.creation_time.to_le_bytes());
        digest.update(self.source.last_write_time.to_le_bytes());
        digest.update(self.source.change_time.to_le_bytes());
        digest.update(self.source.attributes.to_le_bytes());
        digest.update(self.last_access_time.to_le_bytes());
        digest.update(self.total_bytes.to_le_bytes());
        digest.update((self.streams.len() as u32).to_le_bytes());
        for stream in &self.streams {
            digest.update((stream.name_utf16.len() as u32).to_le_bytes());
            for unit in &stream.name_utf16 { digest.update(unit.to_le_bytes()); }
            digest.update(stream.offset.to_le_bytes());
            digest.update(stream.length.to_le_bytes());
        }
        digest.update((self.extended_attributes.len() as u32).to_le_bytes());
        for attribute in &self.extended_attributes {
            digest.update([attribute.flags, attribute.name.len() as u8]);
            digest.update((attribute.value.len() as u16).to_le_bytes());
            digest.update(&attribute.name);
            digest.update(&attribute.value);
        }
        Ok(digest.finalize().into())
    }

    pub(super) fn validate(&self, max_bytes: u64) -> Result<(), NativeError> {
        qualify_source(self.source, self.last_access_time)?;
        if self.streams.is_empty() || self.streams.len() > MOVE_FILE_STREAM_MAX_COUNT
            || !self.streams[0].name_utf16.is_empty()
            || self.streams[0].length != self.source.length {
            return Err(NativeError::UnsafeObject);
        }
        let mut offset = 0u64;
        let mut metadata_bytes = 0usize;
        for (index, stream) in self.streams.iter().enumerate() {
            validate_stream_name(&stream.name_utf16, index == 0)?;
            if stream.offset != offset || (index > 1
                && self.streams[index - 1].name_utf16 >= stream.name_utf16) {
                return Err(NativeError::UnsafeObject);
            }
            for previous in &self.streams[..index] {
                if stream_names_equal(&previous.name_utf16, &stream.name_utf16)? {
                    return Err(NativeError::UnsafeObject);
                }
            }
            offset = offset.checked_add(stream.length).ok_or(NativeError::LimitExceeded)?;
            metadata_bytes = metadata_bytes.checked_add(24 + stream.name_utf16.len() * 2)
                .ok_or(NativeError::LimitExceeded)?;
        }
        if offset != self.total_bytes || offset > max_bytes || offset > i64::MAX as u64 {
            return Err(NativeError::LimitExceeded);
        }
        for (index, attribute) in self.extended_attributes.iter().enumerate() {
            validate_ea(attribute)?;
            if index > 0 && self.extended_attributes[index - 1].name >= attribute.name {
                return Err(NativeError::UnsafeObject);
            }
            if self.extended_attributes[..index].iter().any(|previous|
                previous.name.eq_ignore_ascii_case(&attribute.name)) {
                return Err(NativeError::UnsafeObject);
            }
            metadata_bytes = metadata_bytes.checked_add(ea_record_size(attribute)?)
                .ok_or(NativeError::LimitExceeded)?;
        }
        if metadata_bytes > MOVE_FILE_METADATA_MAX_BYTES { return Err(NativeError::LimitExceeded); }
        Ok(())
    }

    pub(super) fn same_source_metadata(&self, current: &Self, renamed: bool) -> bool {
        let left = self.source;
        let right = current.source;
        left.identity == right.identity && left.directory == right.directory
            && left.creation_time == right.creation_time && left.length == right.length
            && left.last_write_time == right.last_write_time && left.attributes == right.attributes
            && (renamed || left.change_time == right.change_time)
            && self.streams == current.streams && self.extended_attributes == current.extended_attributes
            && self.total_bytes == current.total_bytes
    }

    pub(super) fn same_destination_metadata(&self, current: &Self) -> bool {
        let left = self.source;
        let right = current.source;
        left.creation_time == right.creation_time && left.length == right.length
            && left.last_write_time == right.last_write_time && left.attributes == right.attributes
            && self.last_access_time == current.last_access_time
            && self.streams == current.streams && self.extended_attributes == current.extended_attributes
            && self.total_bytes == current.total_bytes
    }
}

pub(super) fn qualify_source(snapshot: ObjectSnapshot, last_access: i64) -> Result<(), NativeError> {
    // Read-only is excluded before intake: known metadata recovery must reopen
    // the private target with its original write/flush rights, without toggling
    // an attribute on the source or another link. The internal EA attribute is
    // never inferred from EA content; both native observations stay exact.
    const ORDINARY: u32 = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM
        | FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_NORMAL | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
        | FILE_ATTRIBUTE_TEMPORARY | FILE_ATTRIBUTE_EA;
    if snapshot.directory || !snapshot.identity.nonzero() || snapshot.identity.id128_parts().is_none() || snapshot.creation_time <= 0
        || snapshot.last_write_time <= 0 || snapshot.change_time <= 0 || last_access <= 0
        || snapshot.attributes == 0 || snapshot.attributes & !ORDINARY != 0
        || (snapshot.attributes & FILE_ATTRIBUTE_NORMAL != 0
            && snapshot.attributes & !FILE_ATTRIBUTE_EA != FILE_ATTRIBUTE_NORMAL) {
        return Err(NativeError::UnsafeObject);
    }
    Ok(())
}

pub(super) fn read_metadata(file: &File, scheme: WindowsIdentityScheme, max_bytes: u64)
    -> Result<MoveFileMetadata, NativeError> {
    let source = snapshot_with_scheme(file, scheme)?;
    let basic = read_basic(file)?;
    qualify_source(source, basic.LastAccessTime)?;
    let mut streams = read_streams(file)?;
    streams.sort_by(|left, right| left.name_utf16.cmp(&right.name_utf16));
    let mut total_bytes = 0u64;
    for stream in &mut streams {
        stream.offset = total_bytes;
        total_bytes = total_bytes.checked_add(stream.length).ok_or(NativeError::LimitExceeded)?;
    }
    let mut extended_attributes = read_eas(file)?;
    extended_attributes.sort_by(|left, right| left.name.cmp(&right.name));
    if snapshot_with_scheme(file, scheme)? != source
        || basic.CreationTime != source.creation_time || basic.LastWriteTime != source.last_write_time
        || basic.ChangeTime != source.change_time || basic.FileAttributes != source.attributes {
        return Err(NativeError::VersionConflict);
    }
    let result = MoveFileMetadata { source, last_access_time: basic.LastAccessTime,
        streams, extended_attributes, total_bytes };
    result.validate(max_bytes)?;
    Ok(result)
}

pub(super) fn read_basic(file: &File) -> Result<FILE_BASIC_INFO, NativeError> {
    let mut basic = FILE_BASIC_INFO::default();
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
    // SAFETY: the live handle and initialized fixed-size output remain valid.
    if unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileBasicInfo,
        (&mut basic as *mut FILE_BASIC_INFO).cast(), size_of::<FILE_BASIC_INFO>() as u32) } == 0 {
        return Err(io_error(std::io::Error::last_os_error()));
    }
    Ok(basic)
}

pub(super) fn apply_basic(file: &File, metadata: &MoveFileMetadata) -> Result<(), NativeError> {
    let basic = FILE_BASIC_INFO { CreationTime: metadata.source.creation_time,
        LastAccessTime: metadata.last_access_time, LastWriteTime: metadata.source.last_write_time,
        ChangeTime: 0, FileAttributes: metadata.source.attributes & !FILE_ATTRIBUTE_EA };
    // SAFETY: only the held private stage is modified. ChangeTime remains
    // namespace-derived and the internal EA bit is not user-settable; EA
    // contents are set and verified independently. No security is changed.
    if unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileBasicInfo,
        (&basic as *const FILE_BASIC_INFO).cast(), size_of::<FILE_BASIC_INFO>() as u32) } == 0 {
        return Err(io_error(std::io::Error::last_os_error()));
    }
    Ok(())
}

pub(super) fn read_streams(file: &File) -> Result<Vec<MoveFileStream>, NativeError> {
    read_streams_checked(file, false)
}

pub(super) fn read_directory_streams(file: &File) -> Result<Vec<MoveFileStream>, NativeError> {
    read_streams_checked(file, true)
}

fn read_streams_checked(file: &File, allow_empty: bool) -> Result<Vec<MoveFileStream>, NativeError> {
    let mut capacity = 4096usize;
    loop {
        let mut words = vec![0u64; capacity.div_ceil(8)];
        let mut io = IO_STATUS_BLOCK::default();
        crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
        // SAFETY: aligned initialized output and live synchronous handle.
        let status = unsafe { NtQueryInformationFile(file.as_raw_handle(), &mut io,
            words.as_mut_ptr().cast(), capacity as u32, FileStreamInformation) };
        #[cfg(test)]
        if status != 0 && status != STATUS_BUFFER_OVERFLOW && status != STATUS_BUFFER_TOO_SMALL {
            eprintln!("move stream query directory={allow_empty}, status={status:#x}, io={:#x}, initialized={}", unsafe { io.Anonymous.Status }, io.Information);
        }
        if status == STATUS_BUFFER_OVERFLOW || status == STATUS_BUFFER_TOO_SMALL {
            capacity = grow_metadata_buffer(capacity)?;
            continue;
        }
        require_query_success(status, &io)?;
        if allow_empty && io.Information == 0 { return Ok(Vec::new()); }
        let bytes = initialized_bytes(&words, io.Information, capacity)?;
        return parse_streams(bytes);
    }
}

fn parse_streams(bytes: &[u8]) -> Result<Vec<MoveFileStream>, NativeError> {
    let mut result = Vec::new();
    let mut offset = 0usize;
    loop {
        let header = bytes.get(offset..offset.checked_add(24).ok_or(NativeError::UnsafeObject)?)
            .ok_or(NativeError::UnsafeObject)?;
        let next = u32::from_le_bytes(header[0..4].try_into().map_err(|_| NativeError::UnsafeObject)?) as usize;
        let length = u32::from_le_bytes(header[4..8].try_into().map_err(|_| NativeError::UnsafeObject)?) as usize;
        let stream_size = i64::from_le_bytes(header[8..16].try_into().map_err(|_| NativeError::UnsafeObject)?);
        let allocation = i64::from_le_bytes(header[16..24].try_into().map_err(|_| NativeError::UnsafeObject)?);
        if length > MOVE_FILE_METADATA_MAX_BYTES || length % 2 != 0 || stream_size < 0 || allocation < 0
            || (next != 0 && (next % 8 != 0 || next < 24 + length)) {
            return Err(NativeError::UnsafeObject);
        }
        let end = offset.checked_add(24).and_then(|start| start.checked_add(length))
            .ok_or(NativeError::UnsafeObject)?;
        let raw = bytes.get(offset + 24..end).ok_or(NativeError::UnsafeObject)?;
        let mut name: Vec<_> = raw.chunks_exact(2).map(|unit| u16::from_le_bytes([unit[0], unit[1]])).collect();
        if name == "::$DATA".encode_utf16().collect::<Vec<_>>() { name.clear(); }
        validate_stream_name(&name, name.is_empty())?;
        result.push(MoveFileStream { name_utf16: name, offset: 0, length: stream_size as u64 });
        if result.len() > MOVE_FILE_STREAM_MAX_COUNT { return Err(NativeError::LimitExceeded); }
        if next == 0 {
            if bytes.len() - end > 8 { return Err(NativeError::UnsafeObject); }
            return Ok(result);
        }
        offset = offset.checked_add(next).ok_or(NativeError::UnsafeObject)?;
        if offset >= bytes.len() { return Err(NativeError::UnsafeObject); }
    }
}

pub(super) fn read_eas(file: &File) -> Result<Vec<MoveFileExtendedAttribute>, NativeError> {
    let mut size = 0u32;
    let mut io = IO_STATUS_BLOCK::default();
    crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
    // SAFETY: FileEaInformation is one ULONG in an initialized output.
    let status = unsafe { NtQueryInformationFile(file.as_raw_handle(), &mut io,
        (&mut size as *mut u32).cast(), size_of::<u32>() as u32, FileEaInformation) };
    #[cfg(test)]
    if status != 0 { eprintln!("move EA-size query status={status:#x}, io={:#x}", unsafe { io.Anonymous.Status }); }
    require_query_success(status, &io)?;
    if io.Information != size_of::<u32>() { return Err(NativeError::UnsafeObject); }
    if size == 0 { return Ok(Vec::new()); }
    if size as usize > MOVE_FILE_METADATA_MAX_BYTES { return Err(NativeError::LimitExceeded); }
    let mut capacity = (size as usize).max(4096).next_power_of_two();
    loop {
        let mut words = vec![0u64; capacity.div_ceil(8)];
        let mut io = IO_STATUS_BLOCK::default();
        crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::Metadata);
        // SAFETY: aligned bounded output, no selector and scan from entry one.
        let status = unsafe { NtQueryEaFile(file.as_raw_handle(), &mut io, words.as_mut_ptr().cast(),
            capacity as u32, false, null(), 0, null(), true) };
        if status == STATUS_BUFFER_OVERFLOW || status == STATUS_BUFFER_TOO_SMALL {
            capacity = grow_metadata_buffer(capacity)?;
            continue;
        }
        if status == STATUS_NO_EAS_ON_FILE || status == STATUS_NO_MORE_EAS {
            return Err(NativeError::VersionConflict);
        }
        require_query_success(status, &io)?;
        return parse_eas(initialized_bytes(&words, io.Information, capacity)?);
    }
}

fn parse_eas(bytes: &[u8]) -> Result<Vec<MoveFileExtendedAttribute>, NativeError> {
    let mut result = Vec::new();
    let mut offset = 0usize;
    loop {
        let header = bytes.get(offset..offset.checked_add(8).ok_or(NativeError::UnsafeObject)?)
            .ok_or(NativeError::UnsafeObject)?;
        let next = u32::from_le_bytes(header[..4].try_into().map_err(|_| NativeError::UnsafeObject)?) as usize;
        let name_length = header[5] as usize;
        let value_length = u16::from_le_bytes([header[6], header[7]]) as usize;
        let record_size = 8usize.checked_add(name_length).and_then(|size| size.checked_add(1 + value_length))
            .ok_or(NativeError::UnsafeObject)?;
        if next != 0 && (next % 4 != 0 || next < record_size) { return Err(NativeError::UnsafeObject); }
        let end = offset.checked_add(record_size).ok_or(NativeError::UnsafeObject)?;
        let record = bytes.get(offset..end).ok_or(NativeError::UnsafeObject)?;
        if record[8 + name_length] != 0 { return Err(NativeError::UnsafeObject); }
        let attribute = MoveFileExtendedAttribute { flags: header[4], name: record[8..8 + name_length].to_vec(),
            value: record[9 + name_length..].to_vec() };
        validate_ea(&attribute)?;
        result.push(attribute);
        if next == 0 {
            if bytes.len() - end >= 4 { return Err(NativeError::UnsafeObject); }
            return Ok(result);
        }
        offset = offset.checked_add(next).ok_or(NativeError::UnsafeObject)?;
        if offset >= bytes.len() { return Err(NativeError::UnsafeObject); }
    }
}

pub(super) fn apply_eas(file: &File, attributes: &[MoveFileExtendedAttribute]) -> Result<(), NativeError> {
    if attributes.is_empty() { return Ok(()); }
    let bytes = encode_eas(attributes)?;
    let mut words = vec![0u64; bytes.len().div_ceil(8)];
    // SAFETY: a live aligned initialized allocation is viewed only as bytes.
    let aligned = unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), words.len() * 8) };
    aligned[..bytes.len()].copy_from_slice(&bytes);
    let mut io = IO_STATUS_BLOCK::default();
    // SAFETY: this handle belongs to the genuine private stage; no security EA
    // stream, reparse data or user file is opened or replayed by this helper.
    let status = unsafe { NtSetEaFile(file.as_raw_handle(), &mut io, words.as_ptr().cast(), bytes.len() as u32) };
    #[cfg(test)]
    if status != 0 { eprintln!("move EA apply status={status:#x}, io={:#x}", unsafe { io.Anonymous.Status }); }
    require_query_success(status, &io)?;
    Ok(())
}

fn encode_eas(attributes: &[MoveFileExtendedAttribute]) -> Result<Vec<u8>, NativeError> {
    let mut bytes = Vec::new();
    for (index, attribute) in attributes.iter().enumerate() {
        validate_ea(attribute)?;
        let size = ea_record_size(attribute)?;
        let aligned = size.checked_add(3).ok_or(NativeError::LimitExceeded)? & !3;
        let next = if index + 1 == attributes.len() { 0 } else { aligned };
        bytes.extend_from_slice(&(next as u32).to_le_bytes());
        bytes.extend_from_slice(&[attribute.flags, attribute.name.len() as u8]);
        bytes.extend_from_slice(&(attribute.value.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&attribute.name);
        bytes.push(0);
        bytes.extend_from_slice(&attribute.value);
        if next != 0 { bytes.resize(bytes.len() + aligned - size, 0); }
        if bytes.len() > MOVE_FILE_METADATA_MAX_BYTES { return Err(NativeError::LimitExceeded); }
    }
    Ok(bytes)
}

fn validate_ea(attribute: &MoveFileExtendedAttribute) -> Result<(), NativeError> {
    if !matches!(attribute.flags, 0 | 0x80) || attribute.name.is_empty() || attribute.name.len() > u8::MAX as usize
        || attribute.name.contains(&0) || attribute.value.is_empty() || attribute.value.len() > u16::MAX as usize {
        return Err(NativeError::UnsafeObject);
    }
    Ok(())
}

fn ea_record_size(attribute: &MoveFileExtendedAttribute) -> Result<usize, NativeError> {
    9usize.checked_add(attribute.name.len()).and_then(|size| size.checked_add(attribute.value.len()))
        .ok_or(NativeError::LimitExceeded)
}

pub(super) fn validate_stream_name(name: &[u16], default: bool) -> Result<(), NativeError> {
    if default { return if name.is_empty() { Ok(()) } else { Err(NativeError::UnsafeObject) }; }
    let suffix: Vec<_> = ":$DATA".encode_utf16().collect();
    if name.len() <= suffix.len() + 1 || name.len() > (u16::MAX as usize) / 2 - 255
        || name[0] != u16::from(b':') || !name.ends_with(&suffix)
        || name[1..name.len() - suffix.len()].iter().any(|unit| *unit <= 31
            || matches!(*unit, 47 | 58 | 92)) {
        return Err(NativeError::UnsafeObject);
    }
    Ok(())
}

fn stream_names_equal(left: &[u16], right: &[u16]) -> Result<bool, NativeError> {
    if left.is_empty() || right.is_empty() { return Ok(left == right); }
    use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
    // SAFETY: validated bounded UTF-16 names, no pathname interpretation.
    let result = unsafe { CompareStringOrdinal(left.as_ptr(), left.len() as i32,
        right.as_ptr(), right.len() as i32, 1) };
    if result == 0 { return Err(NativeError::Unavailable); }
    Ok(result == CSTR_EQUAL)
}

fn initialized_bytes(words: &[u64], initialized: usize, capacity: usize) -> Result<&[u8], NativeError> {
    if initialized == 0 || initialized > capacity || initialized > words.len() * 8 {
        return Err(NativeError::UnsafeObject);
    }
    // SAFETY: every byte in the allocation was initialized before the native
    // call; parsing is restricted to the kernel-reported initialized prefix.
    Ok(unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), initialized) })
}

fn grow_metadata_buffer(capacity: usize) -> Result<usize, NativeError> {
    capacity.checked_mul(2).filter(|size| *size <= MOVE_FILE_METADATA_MAX_BYTES)
        .ok_or(NativeError::LimitExceeded)
}

fn require_query_success(status: i32, io: &IO_STATUS_BLOCK) -> Result<(), NativeError> {
    // SAFETY: the synchronous native operation initialized this status field.
    let completed = unsafe { io.Anonymous.Status };
    if status != 0 || completed != 0 {
        return Err(if status == STATUS_ACCESS_DENIED || completed == STATUS_ACCESS_DENIED {
            NativeError::AccessDenied
        } else if status == STATUS_OBJECT_NAME_NOT_FOUND || status == STATUS_OBJECT_PATH_NOT_FOUND {
            NativeError::NotFound
        } else {
            NativeError::Unavailable
        });
    }
    Ok(())
}

#[cfg(test)]
#[path = "metadata_tests.rs"]
mod tests;
