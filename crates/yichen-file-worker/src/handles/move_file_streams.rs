//! These are strict, opaque capabilities of the existing owned worker. No
//! selected path, public byte ticket or in-process fallback is accepted here.
use super::*;
use crate::move_file_streams::{self as codec, StageProof};
use yichen_file_native::{MoveFileMetadata, MoveFilePublicationProof, MoveFileRetirementProof, MoveFileStageMetadataProof};

pub struct RemoteMoveFileSource { held: Arc<Held>, metadata: MoveFileMetadata }
pub struct RemoteMoveFileStage { held: Arc<Held>, metadata: MoveFileMetadata }
pub struct RemoteMoveFilePublicationReady {
    held: Arc<Held>, metadata: MoveFileMetadata, proof: MoveFileStageMetadataProof,
}

fn metadata_reply(reply: Reply, max_bytes: u64) -> Result<MoveFileMetadata, NativeError> {
    match &reply.frame.header {
        Header::Reply { result: Ok(Value::MoveFileMetadata { digest }), .. } =>
            codec::decode_metadata(&reply.frame.bytes, *digest, max_bytes),
        _ => Err(NativeError::Unavailable),
    }
}

fn stage_proof_reply(reply: Reply, metadata: &MoveFileMetadata) -> Result<MoveFileStageMetadataProof, NativeError> {
    if !reply.frame.bytes.is_empty() { return Err(NativeError::EffectUncertain); }
    match &reply.frame.header {
        Header::Reply { result: Ok(Value::MoveFileStageProof { proof }), .. } =>
            proof.native(metadata).map_err(|_| NativeError::EffectUncertain),
        _ => Err(NativeError::EffectUncertain),
    }
}

impl RemoteDirectory {
    pub fn open_move_file_source(&self, name: &OsStr, expected: ObjectSnapshot, max_bytes: u64)
        -> Result<RemoteMoveFileSource, NativeError> {
        self.require_strict()?;
        let held = opened(self.held.worker.clone(), self.held.worker.call(Command::OpenMoveFileSource {
            cap: self.held.cap.clone(), name: wire::wide(name), expected: expected.into(), max_bytes }, Vec::new(), None)?,
            Kind::MoveFileSource)?;
        let metadata = metadata_reply(held.worker.call(Command::MoveFileSourceMetadata { cap: held.cap.clone() },
            Vec::new(), None)?, max_bytes)?;
        if metadata.source != expected { return Err(NativeError::VersionConflict); }
        Ok(RemoteMoveFileSource { held, metadata })
    }

    pub fn reopen_move_file_source(&self, name: &OsStr, metadata: MoveFileMetadata, max_bytes: u64)
        -> Result<RemoteMoveFileSource, NativeError> {
        self.require_strict()?;
        let (bytes, digest) = codec::encode_metadata(&metadata)?;
        if metadata.total_bytes > max_bytes { return Err(NativeError::LimitExceeded); }
        let held = opened(self.held.worker.clone(), self.held.worker.call(Command::ReopenMoveFileSource {
            cap: self.held.cap.clone(), name: wire::wide(name), digest, max_bytes }, bytes, None)?, Kind::MoveFileSource)?;
        let actual = metadata_reply(held.worker.call(Command::MoveFileSourceMetadata { cap: held.cap.clone() },
            Vec::new(), None)?, max_bytes)?;
        if actual != metadata { return Err(NativeError::VersionConflict); }
        Ok(RemoteMoveFileSource { held, metadata })
    }
}

impl RemoteMoveFileSource {
    pub fn metadata(&self) -> Result<MoveFileMetadata, NativeError> {
        let actual = metadata_reply(self.held.worker.call(Command::MoveFileSourceMetadata { cap: self.held.cap.clone() },
            Vec::new(), None)?, self.metadata.total_bytes)?;
        if actual != self.metadata { return Err(NativeError::VersionConflict); }
        Ok(actual)
    }
    pub fn verify_metadata(&self, digest: [u8; 32]) -> Result<ObjectSnapshot, NativeError> {
        if digest != self.metadata.digest()? { return Err(NativeError::VersionConflict); }
        let actual = snapshot(self.held.worker.call(Command::VerifyMoveFileSource { cap: self.held.cap.clone(), digest },
            Vec::new(), None)?)?;
        if actual != self.metadata.source { return Err(NativeError::VersionConflict); }
        Ok(actual)
    }
    pub fn read_range(&mut self, digest: [u8; 32], offset: u64, length: u32) -> Result<Vec<u8>, NativeError> {
        qualify_range(&self.metadata, digest, offset, length as usize)?;
        read_reply(self.held.worker.call(Command::ReadMoveFileSource { cap: self.held.cap.clone(), digest, offset, length },
            Vec::new(), None)?, length)
    }
    pub fn retire_to(&self, private: &RemotePrivateDirectory, name: &str, digest: [u8; 32])
        -> Result<MoveFileRetirementProof, NativeError> {
        if !Arc::ptr_eq(&self.held.worker, &private.held.worker) || self.held.cap.root != private.held.cap.root {
            return Err(NativeError::AccessDenied);
        }
        if digest != self.metadata.digest()? { return Err(NativeError::VersionConflict); }
        let reply = self.held.worker.call(Command::RetireMoveFileSource { cap: self.held.cap.clone(),
            private: private.held.cap.clone(), name: name.into(), digest }, Vec::new(), None)?;
        if !reply.frame.bytes.is_empty() { return Err(NativeError::EffectUncertain); }
        match &reply.frame.header {
            Header::Reply { result: Ok(Value::MoveFileRetirementProof { proof }), .. } =>
                proof.native(self.metadata.source).map_err(|_| NativeError::EffectUncertain),
            _ => Err(NativeError::EffectUncertain),
        }
    }
}

impl RemotePrivateDirectory {
    pub fn prepare_move_file_stage(&self, name: &OsStr, file: RemoteFile, expected: ObjectSnapshot,
        metadata: MoveFileMetadata, max_bytes: u64) -> Result<RemoteMoveFileStage, NativeError> {
        self.move_stage(name, file, expected, metadata, max_bytes, false)
    }
    pub fn reopen_move_file_stage(&self, name: &OsStr, file: RemoteFile, original: ObjectSnapshot,
        metadata: MoveFileMetadata, max_bytes: u64) -> Result<RemoteMoveFileStage, NativeError> {
        self.move_stage(name, file, original, metadata, max_bytes, true)
    }
    fn move_stage(&self, name: &OsStr, file: RemoteFile, expected: ObjectSnapshot,
        metadata: MoveFileMetadata, max_bytes: u64, reopen: bool) -> Result<RemoteMoveFileStage, NativeError> {
        if !Arc::ptr_eq(&self.held.worker, &file.held.worker) || self.held.cap.root != file.held.cap.root {
            return Err(NativeError::AccessDenied);
        }
        let (bytes, digest) = codec::encode_metadata(&metadata)?;
        if metadata.total_bytes > max_bytes { return Err(NativeError::LimitExceeded); }
        let command = if reopen { Command::ReopenMoveFileStage { cap: self.held.cap.clone(), file: file.held.cap.clone(),
            name: wire::wide(name), original: expected.into(), digest, max_bytes } }
            else { Command::PrepareMoveFileStage { cap: self.held.cap.clone(), file: file.held.cap.clone(),
                name: wire::wide(name), expected: expected.into(), digest, max_bytes } };
        let reply = self.held.worker.call(command, bytes, None)?;
        Ok(RemoteMoveFileStage { held: opened(self.held.worker.clone(), reply, Kind::MoveFileStage)
            .map_err(|_| NativeError::EffectUncertain)?, metadata })
    }
    pub fn reopen_move_file_publication_ready(&self, name: &OsStr, proof: MoveFileStageMetadataProof,
        metadata: MoveFileMetadata, max_bytes: u64) -> Result<RemoteMoveFilePublicationReady, NativeError> {
        let (bytes, digest) = codec::encode_metadata(&metadata)?;
        if metadata.total_bytes > max_bytes { return Err(NativeError::LimitExceeded); }
        StageProof::from(proof).native(&metadata)?;
        let held = opened(self.held.worker.clone(), self.held.worker.call(Command::ReopenMoveFileReady {
            cap: self.held.cap.clone(), name: wire::wide(name), proof: proof.into(), digest, max_bytes }, bytes, None)?,
            Kind::MoveFilePublicationReady)?;
        let actual = stage_proof_reply(held.worker.call(Command::MoveFileReadyProof { cap: held.cap.clone() }, Vec::new(), None)?,
            &metadata)?;
        if actual != proof { return Err(NativeError::VersionConflict); }
        Ok(RemoteMoveFilePublicationReady { held, metadata, proof })
    }
}

impl RemoteMoveFileStage {
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        snapshot(self.held.worker.call(Command::Snapshot { cap: self.held.cap.clone() }, Vec::new(), None)?)
    }
    pub fn read_range(&mut self, digest: [u8; 32], offset: u64, length: u32) -> Result<Vec<u8>, NativeError> {
        qualify_range(&self.metadata, digest, offset, length as usize)?;
        read_reply(self.held.worker.call(Command::ReadMoveFileStage { cap: self.held.cap.clone(), digest, offset, length },
            Vec::new(), None)?, length)
    }
    pub fn write_range(&mut self, digest: [u8; 32], offset: u64, bytes: &[u8]) -> Result<(), NativeError> {
        qualify_range(&self.metadata, digest, offset, bytes.len())?;
        unit(self.held.worker.call(Command::WriteMoveFileStage { cap: self.held.cap.clone(), digest, offset }, bytes.to_vec(), None)?)
    }
    pub fn apply_metadata(self, digest: [u8; 32]) -> Result<RemoteMoveFilePublicationReady, NativeError> {
        if digest != self.metadata.digest()? { return Err(NativeError::VersionConflict); }
        let held = opened(self.held.worker.clone(), self.held.worker.call(Command::ApplyMoveFileMetadata {
            cap: self.held.cap.clone(), digest }, Vec::new(), None)?, Kind::MoveFilePublicationReady)
            .map_err(|_| NativeError::EffectUncertain)?;
        let proof = stage_proof_reply(held.worker.call(Command::MoveFileReadyProof { cap: held.cap.clone() }, Vec::new(), None)?,
            &self.metadata)?;
        Ok(RemoteMoveFilePublicationReady { held, metadata: self.metadata, proof })
    }
}

impl RemoteMoveFilePublicationReady {
    pub fn metadata_proof(&self) -> Result<MoveFileStageMetadataProof, NativeError> {
        let actual = stage_proof_reply(self.held.worker.call(Command::MoveFileReadyProof { cap: self.held.cap.clone() },
            Vec::new(), None)?, &self.metadata)?;
        if actual != self.proof { return Err(NativeError::EffectUncertain); }
        Ok(actual)
    }
    pub fn publish(self, parent: &RemoteDirectory, name: &str, digest: [u8; 32]) -> Result<MoveFilePublicationProof, NativeError> {
        parent.require_strict()?;
        if !Arc::ptr_eq(&self.held.worker, &parent.held.worker) || self.held.cap.root != parent.held.cap.root {
            return Err(NativeError::AccessDenied);
        }
        if digest != self.metadata.digest()? { return Err(NativeError::VersionConflict); }
        let reply = self.held.worker.call(Command::PublishMoveFileReady { cap: self.held.cap.clone(),
            parent: parent.held.cap.clone(), name: name.into(), digest }, Vec::new(), None)?;
        if !reply.frame.bytes.is_empty() { return Err(NativeError::EffectUncertain); }
        match &reply.frame.header {
            Header::Reply { result: Ok(Value::MoveFilePublicationProof { proof }), .. } =>
                proof.native(self.proof.after).map_err(|_| NativeError::EffectUncertain),
            _ => Err(NativeError::EffectUncertain),
        }
    }
}

fn read_reply(mut reply: Reply, length: u32) -> Result<Vec<u8>, NativeError> {
    if length as usize > crate::binary_io::MAX_BYTES { return Err(NativeError::LimitExceeded); }
    match &reply.frame.header {
        Header::Reply { result: Ok(Value::Bytes { length: actual }), .. }
            if *actual == length && reply.frame.bytes.len() == length as usize => Ok(std::mem::take(&mut reply.frame.bytes)),
        _ => Err(NativeError::Unavailable),
    }
}

fn qualify_range(metadata: &MoveFileMetadata, digest: [u8; 32], offset: u64, length: usize) -> Result<(), NativeError> {
    if length > crate::binary_io::MAX_BYTES { return Err(NativeError::LimitExceeded); }
    if digest != metadata.digest()? || offset.checked_add(length as u64).is_none_or(|end| end > metadata.total_bytes) {
        return Err(NativeError::VersionConflict);
    }
    Ok(())
}
