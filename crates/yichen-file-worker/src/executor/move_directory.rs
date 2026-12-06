use super::*;
use crate::move_directory as codec;

pub(super) fn execute(store: &CapStore, command: Command, bytes: &[u8], record: Arc<Record>, slot: Option<crate::caps::Slot>)
    -> Result<(Value, Vec<u8>), NativeError> {
    match command {
        Command::MoveDirectoryMetadata { .. } => {
            let (bytes, digest) = codec::encode(&directory(&record)?.move_directory_metadata()?)?;
            Ok((Value::MoveDirectoryMetadata { digest }, bytes))
        }
        Command::ApplyMoveDirectoryMetadata { expected, digest, .. } => {
            if !record.has_move_directory_stage_origin() { return Err(NativeError::AccessDenied); }
            let metadata = codec::decode(bytes, digest)?;
            let actual = directory(&record)?.apply_move_directory_metadata(expected.into(), &metadata)?;
            Ok((Value::Snapshot { snapshot: actual.into() }, Vec::new()))
        }
        Command::CreateMoveDirectoryStage { parent, name, .. } => {
            let target = store.get(&parent)?; super::move_file_streams::same_root(&record, &target)?;
            let (native, proof) = private(&record)?.create_move_directory_stage(&name, directory(&target)?)?;
            let cap = store.insert(slot.ok_or(NativeError::LimitExceeded)?, Object::MoveDirectoryStage(native),
                Some(record.clone()), record.root.clone(), record.slow, record.scheme)?;
            Ok((Value::MoveDirectoryOpened { cap, scheme: record.scheme.into(), proof: proof.into() }, Vec::new()))
        }
        Command::OpenMoveDirectory { name, expected, stage, .. } => {
            if stage && !wire::os(&name).to_string_lossy().starts_with("stage-") { return Err(NativeError::UnsafeObject); }
            let native = private(&record)?.open_move_directory(&wire::os(&name), expected.into())?;
            let object = if stage { Object::MoveDirectoryStage(native) } else { Object::Directory(native) };
            let cap = store.insert(slot.ok_or(NativeError::LimitExceeded)?, object, Some(record.clone()),
                record.root.clone(), record.slow, record.scheme)?;
            Ok((Value::Opened { cap, scheme: record.scheme.into() }, Vec::new()))
        }
        Command::PublishMoveDirectoryStage { parent, stage_name, expected, name, parent_dacl_sha256, .. } => {
            let target = store.get(&parent)?; super::move_file_streams::same_root(&record, &target)?;
            let actual = private(&record)?.publish_move_directory_stage(&wire::os(&stage_name), expected.into(),
                directory(&target)?, &name, parent_dacl_sha256)?;
            Ok((Value::Snapshot { snapshot: actual.into() }, Vec::new()))
        }
        _ => Err(NativeError::AccessDenied),
    }
}
