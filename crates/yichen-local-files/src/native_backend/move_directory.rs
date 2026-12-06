use super::{Directory, PrivateDirectory};
use std::ffi::OsStr;
use yichen_file_native::{MoveDirectoryMetadata, MoveDirectoryStageProof, NativeError, ObjectSnapshot};

impl Directory {
    pub fn move_directory_metadata(&self) -> Result<MoveDirectoryMetadata, NativeError> {
        match self { Self::InProcess(v) => v.move_directory_metadata(), Self::Worker(v) => v.move_directory_metadata() }
    }
    pub fn apply_move_directory_metadata(&self, expected: ObjectSnapshot, metadata: &MoveDirectoryMetadata)
        -> Result<ObjectSnapshot, NativeError> {
        match self { Self::InProcess(v) => v.apply_move_directory_metadata(expected, metadata),
            Self::Worker(v) => v.apply_move_directory_metadata(expected, metadata) }
    }
}
impl PrivateDirectory {
    pub fn create_move_directory_stage(&self, name: &str, parent: &Directory)
        -> Result<(Directory, MoveDirectoryStageProof), NativeError> {
        match (self, parent) {
            (Self::InProcess(v), Directory::InProcess(parent)) => {
                let (dir, proof) = v.create_move_directory_stage(name, parent)?; Ok((Directory::InProcess(dir), proof))
            }
            (Self::Worker(v), Directory::Worker(parent)) => {
                let (dir, proof) = v.create_move_directory_stage(name, parent)?; Ok((Directory::Worker(dir), proof))
            }
            _ => Err(NativeError::AccessDenied),
        }
    }
    pub fn open_move_directory(&self, name: &OsStr, expected: ObjectSnapshot) -> Result<Directory, NativeError> {
        match self { Self::InProcess(v) => Ok(Directory::InProcess(v.open_move_directory(name, expected)?)),
            Self::Worker(v) => Ok(Directory::Worker(v.open_move_directory(name, expected)?)) }
    }
    pub fn open_move_directory_stage(&self, name: &OsStr, expected: ObjectSnapshot) -> Result<Directory, NativeError> {
        match self { Self::InProcess(v) => Ok(Directory::InProcess(v.open_move_directory(name, expected)?)),
            Self::Worker(v) => Ok(Directory::Worker(v.open_move_directory_stage(name, expected)?)) }
    }
    pub fn publish_move_directory_stage(&self, stage_name: &OsStr, expected: ObjectSnapshot,
        parent: &Directory, name: &str, parent_dacl_sha256: [u8; 32]) -> Result<ObjectSnapshot, NativeError> {
        match (self, parent) {
            (Self::InProcess(v), Directory::InProcess(parent)) => v.publish_move_directory_stage(stage_name, expected, parent, name, parent_dacl_sha256),
            (Self::Worker(v), Directory::Worker(parent)) => v.publish_move_directory_stage(stage_name, expected, parent, name, parent_dacl_sha256),
            _ => Err(NativeError::AccessDenied),
        }
    }
}
