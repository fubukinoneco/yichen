//! Finite delegates on the original lanes/table. Native construction and every
//! effect retain the original strict parent; this module creates no scheduler.
use super::*;
use crate::{caps::Slot, move_file_streams as codec};

pub(super) fn execute(store: &CapStore, command: Command, bytes: &[u8], record: Arc<Record>, slot: Option<Slot>)
    -> Result<(Value, Vec<u8>), NativeError> {
    let root = record.root.clone(); let slow = record.slow; let scheme = record.scheme;
    let mut opened = None;
    let value = match command {
        Command::OpenMoveFileSource { name, expected, max_bytes, .. } => {
            let source = directory(&record)?.open_move_file_source(&wire::os(&name), expected.into(), max_bytes)?;
            opened = Some((Object::MoveFileSource(Mutex::new(source)), Some(record)));
            Value::Unit
        }
        Command::ReopenMoveFileSource { name, digest, max_bytes, .. } => {
            let metadata = codec::decode_metadata(bytes, digest, max_bytes)?;
            let source = directory(&record)?.reopen_move_file_source(&wire::os(&name), metadata, max_bytes)?;
            opened = Some((Object::MoveFileSource(Mutex::new(source)), Some(record)));
            Value::Unit
        }
        Command::MoveFileSourceMetadata { .. } => {
            let metadata = source(&record)?.metadata()?;
            let (bytes, digest) = codec::encode_metadata(&metadata)?;
            return Ok((Value::MoveFileMetadata { digest }, bytes));
        }
        Command::VerifyMoveFileSource { digest, .. } => Value::Snapshot { snapshot: source(&record)?.verify_metadata(digest)?.into() },
        Command::ReadMoveFileSource { digest, offset, length, .. } => {
            if length as usize > binary_io::MAX_BYTES { return Err(NativeError::LimitExceeded); }
            let bytes = source(&record)?.read_range(digest, offset, length)?;
            return Ok((Value::Bytes { length: bytes.len() as u32 }, bytes));
        }
        Command::RetireMoveFileSource { private: cap, name, digest, .. } => {
            let target = store.get(&cap)?;
            same_root(&record, &target)?;
            let proof = source(&record)?.retire_to(private(&target)?, &name, digest)?;
            Value::MoveFileRetirementProof { proof: proof.into() }
        }
        Command::PrepareMoveFileStage { file: cap, name, expected, digest, max_bytes, .. } => {
            let metadata = codec::decode_metadata(bytes, digest, max_bytes)?;
            let source = store.get(&cap)?;
            same_root(&record, &source)?;
            if !source.has_move_stage_origin_in(&record) { return Err(NativeError::AccessDenied); }
            let name = wire::os(&name);
            private(&record)?.qualify_live_owned_staging(&name, &*file(&source)?, expected.into(), max_bytes)?;
            let consumed = store.consume_file(&cap, source)?;
            let native = private(&record)?.prepare_move_file_stage(&name, consumed.file, expected.into(), metadata, max_bytes)?;
            opened = Some((Object::MoveFileStage(Mutex::new(native)), Some(record)));
            Value::Unit
        }
        Command::ReopenMoveFileStage { file: cap, name, original, digest, max_bytes, .. } => {
            let metadata = codec::decode_metadata(bytes, digest, max_bytes)?;
            let source = store.get(&cap)?;
            same_root(&record, &source)?;
            if !source.has_move_stage_origin_in(&record) { return Err(NativeError::AccessDenied); }
            let name = wire::os(&name);
            {
                let native = file(&source)?;
                private(&record)?.qualify_live_owned_staging(&name, &native, native.snapshot()?, max_bytes)?;
            }
            let consumed = store.consume_file(&cap, source)?;
            let native = private(&record)?.reopen_move_file_stage(&name, consumed.file, original.into(), metadata, max_bytes)?;
            opened = Some((Object::MoveFileStage(Mutex::new(native)), Some(record)));
            Value::Unit
        }
        Command::ReadMoveFileStage { digest, offset, length, .. } => {
            if length as usize > binary_io::MAX_BYTES { return Err(NativeError::LimitExceeded); }
            let bytes = stage(&record)?.read_range(digest, offset, length)?;
            return Ok((Value::Bytes { length: bytes.len() as u32 }, bytes));
        }
        Command::WriteMoveFileStage { digest, offset, .. } => {
            if bytes.len() > binary_io::MAX_BYTES { return Err(NativeError::LimitExceeded); }
            stage(&record)?.write_range(digest, offset, bytes)?;
            Value::Unit
        }
        Command::ApplyMoveFileMetadata { cap, digest } => {
            let consumed = store.consume_move_stage(&cap, record)?;
            let native = consumed.native.apply_metadata(digest)?;
            opened = Some((Object::MoveFilePublicationReady(Mutex::new(native)), consumed.parent));
            Value::Unit
        }
        Command::ReopenMoveFileReady { name, proof, digest, max_bytes, .. } => {
            let metadata = codec::decode_metadata(bytes, digest, max_bytes)?;
            let native = private(&record)?.reopen_move_file_publication_ready(&wire::os(&name), proof.native(&metadata)?,
                metadata, max_bytes)?;
            opened = Some((Object::MoveFilePublicationReady(Mutex::new(native)), Some(record)));
            Value::Unit
        }
        Command::MoveFileReadyProof { .. } => Value::MoveFileStageProof { proof: ready(&record)?.metadata_proof().into() },
        Command::PublishMoveFileReady { cap, parent, name, digest } => {
            let target = store.get(&parent)?;
            same_root(&record, &target)?;
            directory(&target)?;
            let consumed = store.consume_move_ready(&cap, record)?;
            let proof = consumed.native.publish(directory(&target)?, &name, digest)?;
            Value::MoveFilePublicationProof { proof: proof.into() }
        }
        _ => return Err(NativeError::AccessDenied),
    };
    if let Some((object, parent)) = opened {
        let cap = store.insert(slot.ok_or(NativeError::EffectUncertain)?, object, parent, root, slow, scheme)
            .map_err(|_| NativeError::EffectUncertain)?;
        return Ok((Value::Opened { cap, scheme: scheme.into() }, Vec::new()));
    }
    Ok((value, Vec::new()))
}

pub(super) fn same_root(left: &Record, right: &Record) -> Result<(), NativeError> {
    if left.root != right.root || left.scheme != right.scheme { return Err(NativeError::AccessDenied); }
    Ok(())
}
fn source(record: &Record) -> Result<std::sync::MutexGuard<'_, yichen_file_native::NativeMoveFileSource>, NativeError> {
    match &record.object { Object::MoveFileSource(value) => value.lock().map_err(|_| NativeError::Unavailable),
        _ => Err(NativeError::AccessDenied) }
}
fn stage(record: &Record) -> Result<std::sync::MutexGuard<'_, yichen_file_native::NativeMoveFileStage>, NativeError> {
    match &record.object { Object::MoveFileStage(value) => value.lock().map_err(|_| NativeError::Unavailable),
        _ => Err(NativeError::AccessDenied) }
}
fn ready(record: &Record) -> Result<std::sync::MutexGuard<'_, yichen_file_native::NativeMoveFilePublicationReady>, NativeError> {
    match &record.object { Object::MoveFilePublicationReady(value) => value.lock().map_err(|_| NativeError::Unavailable),
        _ => Err(NativeError::AccessDenied) }
}
