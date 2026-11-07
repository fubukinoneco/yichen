use super::*;
use crate::move_directory as codec;
use yichen_file_native::{MoveDirectoryMetadata, MoveDirectoryStageProof};

impl RemoteDirectory {
    pub fn move_directory_metadata(&self) -> Result<MoveDirectoryMetadata, NativeError> {
        self.require_strict()?;
        let reply = self.call(Command::MoveDirectoryMetadata { cap: self.held.cap.clone() })?;
        match &reply.frame.header {
            Header::Reply { result: Ok(Value::MoveDirectoryMetadata { digest }), .. } => codec::decode(&reply.frame.bytes, *digest),
            _ => Err(NativeError::Unavailable),
        }
    }
    pub fn apply_move_directory_metadata(&self, expected: ObjectSnapshot, metadata: &MoveDirectoryMetadata)
        -> Result<ObjectSnapshot, NativeError> {
        self.require_strict()?;
        let (bytes, digest) = codec::encode(metadata)?;
        snapshot(self.held.worker.call(Command::ApplyMoveDirectoryMetadata {
            cap: self.held.cap.clone(), expected: expected.into(), digest }, bytes, None)?)
    }
}

impl RemotePrivateDirectory {
    pub fn create_move_directory_stage(&self, name: &str, parent: &RemoteDirectory)
        -> Result<(RemoteDirectory, MoveDirectoryStageProof), NativeError> {
        parent.require_strict()?;
        if !Arc::ptr_eq(&self.held.worker, &parent.held.worker) { return Err(NativeError::AccessDenied); }
        let mut reply = self.held.worker.call(Command::CreateMoveDirectoryStage {
            cap: self.held.cap.clone(), parent: parent.held.cap.clone(), name: name.into() }, Vec::new(), None)?;
        if !reply.frame.bytes.is_empty() { return Err(NativeError::EffectUncertain); }
        let (cap, scheme, proof) = match &reply.frame.header {
            Header::Reply { result: Ok(Value::MoveDirectoryOpened { cap, scheme, proof }), .. }
                if cap.kind == Kind::MoveDirectoryStage && WindowsIdentityScheme::from(*scheme) == self.held.scheme =>
                (cap.clone(), WindowsIdentityScheme::from(*scheme), (*proof).native().map_err(|_| NativeError::EffectUncertain)?),
            _ => return Err(NativeError::EffectUncertain),
        };
        reply.claim_opened();
        Ok((RemoteDirectory { held: Arc::new(Held { worker: self.held.worker.clone(), cap, scheme }),
            view: None, browse_read_only: false }, proof))
    }
    pub fn open_move_directory(&self, name: &OsStr, expected: ObjectSnapshot) -> Result<RemoteDirectory, NativeError> {
        self.open_move_directory_kind(name, expected, false)
    }
    pub fn open_move_directory_stage(&self, name: &OsStr, expected: ObjectSnapshot) -> Result<RemoteDirectory, NativeError> {
        self.open_move_directory_kind(name, expected, true)
    }
    fn open_move_directory_kind(&self, name: &OsStr, expected: ObjectSnapshot, stage: bool) -> Result<RemoteDirectory, NativeError> {
        let kind = if stage { Kind::MoveDirectoryStage } else { Kind::Directory };
        let held = opened(self.held.worker.clone(), self.held.worker.call(Command::OpenMoveDirectory {
            cap: self.held.cap.clone(), name: wire::wide(name), expected: expected.into(), stage }, Vec::new(), None)?, kind)?;
        Ok(RemoteDirectory { held, view: None, browse_read_only: false })
    }
    pub fn publish_move_directory_stage(&self, stage_name: &OsStr, expected: ObjectSnapshot,
        parent: &RemoteDirectory, name: &str, parent_dacl_sha256: [u8; 32]) -> Result<ObjectSnapshot, NativeError> {
        parent.require_strict()?;
        if !Arc::ptr_eq(&self.held.worker, &parent.held.worker) { return Err(NativeError::AccessDenied); }
        snapshot(self.held.worker.call(Command::PublishMoveDirectoryStage { cap: self.held.cap.clone(),
            parent: parent.held.cap.clone(), stage_name: wire::wide(stage_name), expected: expected.into(),
            name: name.into(), parent_dacl_sha256 }, Vec::new(), None)?)
    }
}
