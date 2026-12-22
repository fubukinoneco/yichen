use super::*;

mod metadata;
mod directory;
pub use metadata::{MoveFileExtendedAttribute, MoveFileMetadata, MoveFileStream};
pub use directory::{MoveDirectoryMetadata, MoveDirectoryStageProof};
use metadata::{apply_basic, apply_eas, read_metadata, read_streams, validate_stream_name};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveFileMetadataCheck { Matched, Changed, Unavailable }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoveFileStageMetadataProof {
    pub before: ObjectSnapshot,
    pub after: ObjectSnapshot,
    pub source_metadata_digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoveFileRetirementProof {
    pub recycled: ObjectSnapshot,
    pub metadata_check: MoveFileMetadataCheck,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoveFilePublicationProof {
    pub publication: NewFilePublication,
    pub metadata_check: MoveFileMetadataCheck,
}

pub struct NativeMoveFileSource {
    file: NativeFile,
    metadata: MoveFileMetadata,
    digest: [u8; 32],
    streams: Vec<File>,
}

pub struct NativeMoveFileStage {
    stage: NativeFile,
    metadata_file: File,
    original_stage: ObjectSnapshot,
    metadata: MoveFileMetadata,
    digest: [u8; 32],
    streams: Vec<Option<File>>,
}

pub struct NativeMoveFilePublicationReady {
    stage: NativeFile,
    metadata_file: File,
    metadata: MoveFileMetadata,
    proof: MoveFileStageMetadataProof,
}

impl NativeDirectory {
    /// No content is opened until this exact regular file's supported metadata
    /// profile is known. The retained DELETE handle is for MoveRename only.
    pub fn open_move_file_source(&self, name: &OsStr, expected: ObjectSnapshot,
        max_bytes: u64) -> Result<NativeMoveFileSource, NativeError> {
        self.require_strict()?;
        metadata::qualify_source(expected, expected.creation_time)?;
        require_local_ntfs(self)?;
        let name = existing_name(name)?;
        let file = nt_open_with_access(Some(self.handle()?), &name, FILE_OPEN, false,
            FILE_READ_ATTRIBUTES | FILE_READ_EA | READ_CONTROL | DELETE | SYNCHRONIZE,
            FILE_SHARE_READ, null_mut())?;
        let native = NativeFile { file, _parent: self.clone(), movable: true, private_stage: None, read_only: false };
        if native.snapshot()? != expected { return Err(NativeError::VersionConflict); }
        let metadata = read_metadata(&native.file, self.0.scheme, max_bytes)?;
        let digest = metadata.digest()?;
        let mut streams = Vec::with_capacity(metadata.streams.len());
        for stream in &metadata.streams {
            let file = nt_open_with_access(Some(self.handle()?), &relative_stream_name(&name, &stream.name_utf16)?,
                FILE_OPEN, false, FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_DELETE, null_mut())?;
            qualify_stream_snapshot(snapshot_with_scheme(&file, self.0.scheme)?, expected, stream.length)?;
            streams.push(file);
        }
        let result = NativeMoveFileSource { file: native, metadata, digest, streams };
        result.verify_metadata(digest)?;
        Ok(result)
    }

    /// Original canonical recovery retains the captured access time and object
    /// version. A fresh observation is not a new selection or a new manifest.
    pub fn reopen_move_file_source(&self, name: &OsStr, original: MoveFileMetadata,
        max_bytes: u64) -> Result<NativeMoveFileSource, NativeError> {
        self.require_strict()?;
        original.validate(max_bytes)?;
        let mut source = self.open_move_file_source(name, original.source, max_bytes)?;
        if !original.same_source_metadata(&source.metadata, false) {
            return Err(NativeError::VersionConflict);
        }
        source.digest = original.digest()?;
        source.metadata = original;
        source.verify_metadata(source.digest)?;
        Ok(source)
    }
}

impl NativeMoveFileSource {
    pub fn metadata(&self) -> Result<MoveFileMetadata, NativeError> {
        self.verify_metadata(self.digest)?;
        Ok(self.metadata.clone())
    }

    pub fn read_range(&mut self, expected_digest: [u8; 32], offset: u64, length: u32)
        -> Result<Vec<u8>, NativeError> {
        require_digest(self.digest, expected_digest)?;
        let ranges = aggregate_ranges(&self.metadata, offset, length as usize)?;
        if self.file.snapshot()? != self.metadata.source { return Err(NativeError::VersionConflict); }
        let mut bytes = vec![0u8; length as usize];
        for range in ranges {
            let file = &mut self.streams[range.stream];
            let stream = &self.metadata.streams[range.stream];
            qualify_stream_snapshot(snapshot_with_scheme(file, self.file._parent.0.scheme)?,
                self.metadata.source, stream.length)?;
            file.seek(SeekFrom::Start(range.stream_offset)).map_err(io_error)?;
            crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::DataRead);
            file.read_exact(&mut bytes[range.buffer_offset..range.buffer_offset + range.length]).map_err(io_error)?;
            qualify_stream_snapshot(snapshot_with_scheme(file, self.file._parent.0.scheme)?,
                self.metadata.source, stream.length)?;
        }
        if self.file.snapshot()? != self.metadata.source { return Err(NativeError::VersionConflict); }
        Ok(bytes)
    }

    pub fn verify_metadata(&self, expected_digest: [u8; 32]) -> Result<ObjectSnapshot, NativeError> {
        require_digest(self.digest, expected_digest)?;
        let current = read_metadata(&self.file.file, self.file._parent.0.scheme, self.metadata.total_bytes)?;
        if !self.metadata.same_source_metadata(&current, false) { return Err(NativeError::VersionConflict); }
        Ok(current.source)
    }

    /// Publish a separately staged copy without broadening file access. A
    /// custom DACL or owner/group mismatch is refused before the rename.
    pub fn publish_copy_with_matching_access(&self, stage: &NativeFile, expected_stage: ObjectSnapshot,
        target: &NativeDirectory, name: &str, expected_digest: [u8; 32]) -> Result<NewFilePublication, NativeError> {
        self.verify_metadata(expected_digest)?;
        stage.publish_new_file_preserving_source_access(target, name, expected_stage, &self.file)
    }

    /// Reuses the original same-volume recycle primitive. Its native rename
    /// fact is preserved even if the following metadata proof is not complete.
    pub fn retire_to(&self, private: &NativePrivateDirectory, recycle_name: &str,
        expected_digest: [u8; 32]) -> Result<MoveFileRetirementProof, NativeError> {
        self.file._parent.require_strict()?;
        private.0.require_strict()?;
        self.verify_metadata(expected_digest)?;
        require_local_ntfs(&private.0)?;
        let recycled = private.receive(&self.file, recycle_name)?;
        let check = match read_metadata(&self.file.file, self.file._parent.0.scheme, self.metadata.total_bytes) {
            Ok(current) if self.metadata.same_source_metadata(&current, true) => MoveFileMetadataCheck::Matched,
            Ok(_) | Err(NativeError::VersionConflict | NativeError::UnsafeObject | NativeError::LimitExceeded) => {
                MoveFileMetadataCheck::Changed
            }
            Err(_) => MoveFileMetadataCheck::Unavailable,
        };
        Ok(MoveFileRetirementProof { recycled, metadata_check: check })
    }
}

impl NativePrivateDirectory {
    /// Only a known original metadata receipt may supply this before/after
    /// proof. This reopens the exact private entity, never a new stream set.
    pub fn reopen_move_file_publication_ready(&self, name: &OsStr,
        proof: MoveFileStageMetadataProof, metadata: MoveFileMetadata, max_bytes: u64)
        -> Result<NativeMoveFilePublicationReady, NativeError> {
        self.0.require_strict()?;
        metadata.validate(max_bytes)?;
        require_local_ntfs(&self.0)?;
        verify_private(self.0.strict_file()?)?;
        if proof.source_metadata_digest != metadata.digest()? || proof.before.directory
            || proof.before.creation_time <= 0 || proof.before.identity != proof.after.identity
            || proof.after.creation_time != metadata.source.creation_time {
            return Err(NativeError::VersionConflict);
        }
        let name = existing_name(name)?;
        let file = nt_open_with_access(Some(self.0.handle()?), &name, FILE_OPEN, false,
            FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES
                | READ_CONTROL | WRITE_DAC | DELETE | SYNCHRONIZE,
            FILE_SHARE_READ, null_mut())?;
        let stage = NativeFile { file, _parent: self.0.clone(), movable: true,
            private_stage: Some(OsString::from_wide(&name)), read_only: false };
        if stage.snapshot()? != proof.after { return Err(NativeError::VersionConflict); }
        verify_private(&stage.file)?;
        let metadata_file = nt_open_with_access(Some(self.0.handle()?), &name, FILE_OPEN, false,
            FILE_READ_ATTRIBUTES | FILE_READ_EA | READ_CONTROL | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, null_mut())?;
        let actual = read_metadata(&metadata_file, self.0.0.scheme, max_bytes)?;
        if actual.source != proof.after || !metadata.same_destination_metadata(&actual) {
            return Err(NativeError::VersionConflict);
        }
        Ok(NativeMoveFilePublicationReady { stage, metadata_file, metadata, proof })
    }

    /// Consumes only the original genuine private work file. Additional stream
    /// CREATEs require the caller's original durable staging/effect intent.
    pub fn prepare_move_file_stage(&self, name: &OsStr, stage: NativeFile,
        expected_stage: ObjectSnapshot, metadata: MoveFileMetadata, max_bytes: u64)
        -> Result<NativeMoveFileStage, NativeError> {
        self.0.require_strict()?;
        stage._parent.require_strict()?;
        metadata.validate(max_bytes)?;
        let (name, metadata_file) = qualify_private_stage(self, name, &stage, expected_stage, false)?;
        let before = read_metadata(&metadata_file, self.0.0.scheme, max_bytes)?;
        if before.total_bytes != 0 || before.streams.len() != 1 || !before.extended_attributes.is_empty() {
            return Err(NativeError::VersionConflict);
        }
        let digest = metadata.digest()?;
        let mut streams = Vec::with_capacity(metadata.streams.len());
        streams.push(None);
        let mut created = false;
        for stream in metadata.streams.iter().skip(1) {
            let opened = nt_open_with_access(Some(self.0.handle()?), &relative_stream_name(&name, &stream.name_utf16)?,
                FILE_CREATE, false, FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_DELETE, null_mut());
            let file = opened.map_err(|error| if created { NativeError::EffectUncertain } else { error })?;
            created = true;
            let current = snapshot_with_scheme(&file, self.0.0.scheme).map_err(|_| NativeError::EffectUncertain)?;
            if current.identity != expected_stage.identity || current.creation_time != expected_stage.creation_time
                || current.directory || current.length != 0 {
                return Err(NativeError::EffectUncertain);
            }
            verify_private(&file).map_err(|_| NativeError::EffectUncertain)?;
            streams.push(Some(file));
        }
        let result = NativeMoveFileStage { stage, metadata_file, original_stage: expected_stage,
            metadata, digest, streams };
        result.qualify_identity().map_err(|error| if created { NativeError::EffectUncertain } else { error })?;
        result.qualify_layout(false).map_err(|error| if created { NativeError::EffectUncertain } else { error })?;
        Ok(result)
    }

    /// Resume can only reopen the known stream set. Missing streams, EA changes
    /// or a changed birth never authorize CREATE or a new staging object.
    pub fn reopen_move_file_stage(&self, name: &OsStr, stage: NativeFile,
        original_stage: ObjectSnapshot, metadata: MoveFileMetadata, max_bytes: u64)
        -> Result<NativeMoveFileStage, NativeError> {
        self.0.require_strict()?;
        stage._parent.require_strict()?;
        metadata.validate(max_bytes)?;
        let (name, metadata_file) = qualify_private_stage(self, name, &stage, original_stage, true)?;
        let current = read_metadata(&metadata_file, self.0.0.scheme, max_bytes)?;
        if !current.extended_attributes.is_empty() { return Err(NativeError::VersionConflict); }
        let mut streams = Vec::with_capacity(metadata.streams.len());
        streams.push(None);
        for stream in metadata.streams.iter().skip(1) {
            let file = nt_open_with_access(Some(self.0.handle()?), &relative_stream_name(&name, &stream.name_utf16)?,
                FILE_OPEN, false, FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_DELETE, null_mut())?;
            let snapshot = snapshot_with_scheme(&file, self.0.0.scheme)?;
            if snapshot.identity != original_stage.identity || snapshot.creation_time != original_stage.creation_time
                || snapshot.directory || snapshot.length > stream.length { return Err(NativeError::VersionConflict); }
            verify_private(&file)?;
            streams.push(Some(file));
        }
        let digest = metadata.digest()?;
        let result = NativeMoveFileStage { stage, metadata_file, original_stage, metadata, digest, streams };
        result.qualify_identity()?;
        result.qualify_layout(false)?;
        Ok(result)
    }
}

impl NativeMoveFileStage {
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> { self.qualify_identity() }

    pub fn write_range(&mut self, expected_digest: [u8; 32], offset: u64, bytes: &[u8])
        -> Result<(), NativeError> {
        self.stage._parent.require_strict()?;
        require_digest(self.digest, expected_digest)?;
        let ranges = aggregate_ranges(&self.metadata, offset, bytes.len())?;
        self.qualify_identity()?;
        for range in ranges {
            let file = self.stream_file(range.stream)?;
            file.seek(SeekFrom::Start(range.stream_offset)).map_err(io_error)?;
            file.write_all(&bytes[range.buffer_offset..range.buffer_offset + range.length]).map_err(io_error)?;
            file.sync_all().map_err(io_error)?;
        }
        self.qualify_identity()?;
        Ok(())
    }

    pub fn read_range(&mut self, expected_digest: [u8; 32], offset: u64, length: u32)
        -> Result<Vec<u8>, NativeError> {
        require_digest(self.digest, expected_digest)?;
        let ranges = aggregate_ranges(&self.metadata, offset, length as usize)?;
        let before = self.qualify_identity()?;
        let mut bytes = vec![0u8; length as usize];
        for range in ranges {
            let file = self.stream_file(range.stream)?;
            file.seek(SeekFrom::Start(range.stream_offset)).map_err(io_error)?;
            crate::read_diagnostics::record(crate::read_diagnostics::ReadEvent::DataRead);
            file.read_exact(&mut bytes[range.buffer_offset..range.buffer_offset + range.length]).map_err(io_error)?;
        }
        if self.qualify_identity()? != before { return Err(NativeError::VersionConflict); }
        Ok(bytes)
    }

    /// The original canonical aggregate SHA/length verification must precede
    /// this command. These are private metadata effects, not public completion.
    pub fn apply_metadata(mut self, expected_digest: [u8; 32])
        -> Result<NativeMoveFilePublicationReady, NativeError> {
        self.stage._parent.require_strict()?;
        require_digest(self.digest, expected_digest)?;
        let before = self.qualify_identity()?;
        self.qualify_layout(true)?;
        for stream in self.streams.iter().flatten() { stream.sync_all().map_err(io_error)?; }
        self.stage.sync()?;
        self.streams.clear();
        apply_eas(&self.metadata_file, &self.metadata.extended_attributes)
            .map_err(|_| NativeError::EffectUncertain)?;
        apply_basic(&self.stage.file, &self.metadata).map_err(|_| NativeError::EffectUncertain)?;
        self.stage.sync().map_err(|_| NativeError::EffectUncertain)?;
        let after = read_metadata(&self.metadata_file, self.stage._parent.0.scheme, self.metadata.total_bytes)
            .map_err(|_| NativeError::EffectUncertain)?;
        if before.identity != after.source.identity || !self.metadata.same_destination_metadata(&after) {
            return Err(NativeError::EffectUncertain);
        }
        let proof = MoveFileStageMetadataProof { before, after: after.source, source_metadata_digest: self.digest };
        Ok(NativeMoveFilePublicationReady { stage: self.stage, metadata_file: self.metadata_file,
            metadata: self.metadata, proof })
    }

    fn qualify_identity(&self) -> Result<ObjectSnapshot, NativeError> {
        let current = self.stage.snapshot()?;
        let metadata_current = snapshot_with_scheme(&self.metadata_file, self.stage._parent.0.scheme)?;
        if current.identity != self.original_stage.identity || current.creation_time != self.original_stage.creation_time
            || current.directory || current != metadata_current {
            return Err(NativeError::VersionConflict);
        }
        Ok(current)
    }

    fn qualify_layout(&self, complete: bool) -> Result<(), NativeError> {
        let mut current = read_streams(&self.metadata_file)?;
        current.sort_by(|left, right| left.name_utf16.cmp(&right.name_utf16));
        if current.len() != self.metadata.streams.len() || current.iter().zip(&self.metadata.streams)
            .any(|(current, expected)| current.name_utf16 != expected.name_utf16
                || current.length > expected.length || (complete && current.length != expected.length)) {
            return Err(NativeError::VersionConflict);
        }
        Ok(())
    }

    fn stream_file(&mut self, index: usize) -> Result<&mut File, NativeError> {
        if index == 0 { return Ok(&mut self.stage.file); }
        self.streams.get_mut(index).and_then(Option::as_mut).ok_or(NativeError::UnsafeObject)
    }
}

impl NativeMoveFilePublicationReady {
    pub fn metadata_proof(&self) -> MoveFileStageMetadataProof { self.proof }

    /// Reuses F20 publication, closes all write-data handles, then verifies the
    /// final file's metadata. Known publication is not lost on a later probe.
    pub fn publish(self, parent: &NativeDirectory, name: &str, expected_digest: [u8; 32])
        -> Result<MoveFilePublicationProof, NativeError> {
        self.stage._parent.require_strict()?;
        parent.require_strict()?;
        require_digest(self.proof.source_metadata_digest, expected_digest)?;
        require_local_ntfs(parent)?;
        let publication = self.stage.publish_new_file(parent, name, self.proof.after)?;
        drop(self.stage);
        let check = match read_metadata(&self.metadata_file, parent.0.scheme, self.metadata.total_bytes) {
            Ok(current) if current.source.identity == publication.snapshot.identity
                && self.metadata.same_destination_metadata(&current) => {
                MoveFileMetadataCheck::Matched
            }
            // Keep the already known publication snapshot. A later external
            // metadata change is a failed preservation proof, not evidence
            // that the original native publication never happened.
            Ok(_) => MoveFileMetadataCheck::Changed,
            Err(NativeError::VersionConflict | NativeError::UnsafeObject | NativeError::LimitExceeded) => {
                MoveFileMetadataCheck::Changed
            }
            Err(_) => MoveFileMetadataCheck::Unavailable,
        };
        Ok(MoveFilePublicationProof { publication, metadata_check: check })
    }
}

fn qualify_private_stage(private: &NativePrivateDirectory, name: &OsStr, stage: &NativeFile,
    expected: ObjectSnapshot, resume: bool) -> Result<(Vec<u16>, File), NativeError> {
    require_local_ntfs(&private.0)?;
    verify_private(private.0.strict_file()?)?;
    verify_private(&stage.file)?;
    if stage.private_stage.is_none() || !stage.movable || expected.directory || expected.creation_time <= 0
        || stage._parent.snapshot()?.identity != private.snapshot()?.identity {
        return Err(NativeError::UnsafeObject);
    }
    let actual = stage.snapshot()?;
    if actual.identity != expected.identity || actual.creation_time != expected.creation_time
        || (!resume && actual != expected) { return Err(NativeError::VersionConflict); }
    let name = existing_name(name)?;
    let metadata_file = nt_open_with_access(Some(private.0.handle()?), &name, FILE_OPEN, false,
        FILE_READ_ATTRIBUTES | FILE_READ_EA | FILE_WRITE_EA | READ_CONTROL | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, null_mut())?;
    if snapshot_with_scheme(&metadata_file, private.0.0.scheme)? != actual {
        return Err(NativeError::VersionConflict);
    }
    verify_private(&metadata_file)?;
    Ok((name, metadata_file))
}

pub(super) fn require_local_ntfs(directory: &NativeDirectory) -> Result<(), NativeError> {
    let evidence = directory.continuity_evidence()?;
    if evidence.profile.scheme != WindowsIdentityScheme::WindowsFileId128
        || !matches!(evidence.profile.provider, WindowsSourceProvider::LocalKernelVolume)
        || !matches!(&evidence.profile.volume, WindowsApiEvidence::Available(volume)
            if volume.filesystem_name.to_string_lossy().eq_ignore_ascii_case("NTFS")) {
        return Err(NativeError::UnsupportedIdentityProfile);
    }
    Ok(())
}

fn relative_stream_name(base: &[u16], stream: &[u16]) -> Result<Vec<u16>, NativeError> {
    validate_stream_name(stream, stream.is_empty())?;
    let size = base.len().checked_add(stream.len()).ok_or(NativeError::LimitExceeded)?;
    if size > u16::MAX as usize / 2 { return Err(NativeError::InvalidName); }
    let mut result = Vec::with_capacity(size);
    result.extend_from_slice(base);
    result.extend_from_slice(stream);
    Ok(result)
}

fn require_digest(actual: [u8; 32], expected: [u8; 32]) -> Result<(), NativeError> {
    if actual != expected { return Err(NativeError::VersionConflict); }
    Ok(())
}

fn qualify_stream_snapshot(current: ObjectSnapshot, expected: ObjectSnapshot, length: u64)
    -> Result<(), NativeError> {
    if current.directory || current.identity != expected.identity || current.creation_time != expected.creation_time
        || current.last_write_time != expected.last_write_time || current.change_time != expected.change_time
        || current.attributes != expected.attributes || current.length != length {
        return Err(NativeError::VersionConflict);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AggregateRange { stream: usize, stream_offset: u64, buffer_offset: usize, length: usize }

fn aggregate_ranges(metadata: &MoveFileMetadata, offset: u64, length: usize)
    -> Result<Vec<AggregateRange>, NativeError> {
    if length > 1_048_576 || offset.checked_add(length as u64).is_none_or(|end| end > metadata.total_bytes) {
        return Err(NativeError::LimitExceeded);
    }
    let mut result = Vec::new();
    let mut next = offset;
    let mut remaining = length;
    for (index, stream) in metadata.streams.iter().enumerate() {
        let end = stream.offset.checked_add(stream.length).ok_or(NativeError::LimitExceeded)?;
        if remaining == 0 { break; }
        if next >= end { continue; }
        if next < stream.offset { return Err(NativeError::UnsafeObject); }
        let count = (end - next).min(remaining as u64) as usize;
        result.push(AggregateRange { stream: index, stream_offset: next - stream.offset,
            buffer_offset: length - remaining, length: count });
        next += count as u64;
        remaining -= count;
    }
    if remaining != 0 { return Err(NativeError::UnsafeObject); }
    Ok(result)
}

#[cfg(test)]
#[path = "move_file_streams/tests.rs"]
mod tests;
