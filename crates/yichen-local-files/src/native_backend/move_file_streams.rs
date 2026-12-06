use super::{Directory, File, PrivateDirectory};
use std::ffi::OsStr;
use yichen_file_native::{MoveFileMetadata, MoveFilePublicationProof, MoveFileRetirementProof,
    MoveFileStageMetadataProof, NativeError, ObjectSnapshot};

pub(crate) enum MoveFileSource {
    InProcess(yichen_file_native::NativeMoveFileSource),
    Worker(yichen_file_worker::RemoteMoveFileSource),
}
pub(crate) enum MoveFileStage {
    InProcess(yichen_file_native::NativeMoveFileStage),
    Worker(yichen_file_worker::RemoteMoveFileStage),
}
pub(crate) enum MoveFilePublicationReady {
    InProcess(yichen_file_native::NativeMoveFilePublicationReady),
    Worker(yichen_file_worker::RemoteMoveFilePublicationReady),
}

impl Directory {
    pub fn open_move_file_source(&self, name: &OsStr, expected: ObjectSnapshot, max_bytes: u64)
        -> Result<MoveFileSource, NativeError> {
        match self {
            Self::InProcess(value) => Ok(MoveFileSource::InProcess(value.open_move_file_source(name, expected, max_bytes)?)),
            Self::Worker(value) => Ok(MoveFileSource::Worker(value.open_move_file_source(name, expected, max_bytes)?)),
        }
    }
    pub fn reopen_move_file_source(&self, name: &OsStr, metadata: MoveFileMetadata, max_bytes: u64)
        -> Result<MoveFileSource, NativeError> {
        match self {
            Self::InProcess(value) => Ok(MoveFileSource::InProcess(value.reopen_move_file_source(name, metadata, max_bytes)?)),
            Self::Worker(value) => Ok(MoveFileSource::Worker(value.reopen_move_file_source(name, metadata, max_bytes)?)),
        }
    }
}
impl MoveFileSource {
    pub fn metadata(&self) -> Result<MoveFileMetadata, NativeError> {
        match self { Self::InProcess(value) => value.metadata(), Self::Worker(value) => value.metadata() }
    }
    pub fn read_range(&mut self, digest: [u8; 32], offset: u64, length: u32) -> Result<Vec<u8>, NativeError> {
        match self { Self::InProcess(value) => value.read_range(digest, offset, length),
            Self::Worker(value) => value.read_range(digest, offset, length) }
    }
    pub fn verify_metadata(&self, digest: [u8; 32]) -> Result<ObjectSnapshot, NativeError> {
        match self { Self::InProcess(value) => value.verify_metadata(digest),
            Self::Worker(value) => value.verify_metadata(digest) }
    }
    pub fn retire_to(&self, private: &PrivateDirectory, name: &str, digest: [u8; 32])
        -> Result<MoveFileRetirementProof, NativeError> {
        match (self, private) {
            (Self::InProcess(value), PrivateDirectory::InProcess(private)) => value.retire_to(private, name, digest),
            (Self::Worker(value), PrivateDirectory::Worker(private)) => value.retire_to(private, name, digest),
            _ => Err(NativeError::AccessDenied),
        }
    }
}
impl PrivateDirectory {
    pub fn prepare_move_file_stage(&self, name: &OsStr, file: File, expected: ObjectSnapshot,
        metadata: MoveFileMetadata, max_bytes: u64) -> Result<MoveFileStage, NativeError> {
        match (self, file) {
            (Self::InProcess(private), File::InProcess(file)) => Ok(MoveFileStage::InProcess(
                private.prepare_move_file_stage(name, file, expected, metadata, max_bytes)?)),
            (Self::Worker(private), File::Worker(file)) => Ok(MoveFileStage::Worker(
                private.prepare_move_file_stage(name, file, expected, metadata, max_bytes)?)),
            _ => Err(NativeError::AccessDenied),
        }
    }
    pub fn reopen_move_file_stage(&self, name: &OsStr, file: File, original: ObjectSnapshot,
        metadata: MoveFileMetadata, max_bytes: u64) -> Result<MoveFileStage, NativeError> {
        match (self, file) {
            (Self::InProcess(private), File::InProcess(file)) => Ok(MoveFileStage::InProcess(
                private.reopen_move_file_stage(name, file, original, metadata, max_bytes)?)),
            (Self::Worker(private), File::Worker(file)) => Ok(MoveFileStage::Worker(
                private.reopen_move_file_stage(name, file, original, metadata, max_bytes)?)),
            _ => Err(NativeError::AccessDenied),
        }
    }
    pub fn reopen_move_file_publication_ready(&self, name: &OsStr, proof: MoveFileStageMetadataProof,
        metadata: MoveFileMetadata, max_bytes: u64) -> Result<MoveFilePublicationReady, NativeError> {
        match self {
            Self::InProcess(private) => Ok(MoveFilePublicationReady::InProcess(
                private.reopen_move_file_publication_ready(name, proof, metadata, max_bytes)?)),
            Self::Worker(private) => Ok(MoveFilePublicationReady::Worker(
                private.reopen_move_file_publication_ready(name, proof, metadata, max_bytes)?)),
        }
    }
}
impl MoveFileStage {
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        match self { Self::InProcess(value) => value.snapshot(), Self::Worker(value) => value.snapshot() }
    }
    pub fn read_range(&mut self, digest: [u8; 32], offset: u64, length: u32) -> Result<Vec<u8>, NativeError> {
        match self { Self::InProcess(value) => value.read_range(digest, offset, length),
            Self::Worker(value) => value.read_range(digest, offset, length) }
    }
    pub fn write_range(&mut self, digest: [u8; 32], offset: u64, bytes: &[u8]) -> Result<(), NativeError> {
        match self { Self::InProcess(value) => value.write_range(digest, offset, bytes),
            Self::Worker(value) => value.write_range(digest, offset, bytes) }
    }
    pub fn apply_metadata(self, digest: [u8; 32]) -> Result<MoveFilePublicationReady, NativeError> {
        match self {
            Self::InProcess(value) => Ok(MoveFilePublicationReady::InProcess(value.apply_metadata(digest)?)),
            Self::Worker(value) => Ok(MoveFilePublicationReady::Worker(value.apply_metadata(digest)?)),
        }
    }
}
impl MoveFilePublicationReady {
    pub fn metadata_proof(&self) -> Result<MoveFileStageMetadataProof, NativeError> {
        match self { Self::InProcess(value) => Ok(value.metadata_proof()), Self::Worker(value) => value.metadata_proof() }
    }
    pub fn publish(self, parent: &Directory, name: &str, digest: [u8; 32])
        -> Result<MoveFilePublicationProof, NativeError> {
        match (self, parent) {
            (Self::InProcess(value), Directory::InProcess(parent)) => value.publish(parent, name, digest),
            (Self::Worker(value), Directory::Worker(parent)) => value.publish(parent, name, digest),
            _ => Err(NativeError::AccessDenied),
        }
    }
}
