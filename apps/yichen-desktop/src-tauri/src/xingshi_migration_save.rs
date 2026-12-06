//! Publish a verified encrypted export through the selected directory handle.
use std::ffi::OsStr;
use std::io::Read;

use sha2::{Digest, Sha256};
use yichen_file_native::{NativeDirectory, NativeError, NativeFile, NativePrivateDirectory, ObjectSnapshot};
use zeroize::Zeroizing;

const STAGE_LEAF: &str = "encrypted.work";
const CHUNK_BYTES: usize = 65_536;
const TARGET_UNAVAILABLE: &str = "xingshi.migration.save_target_exists_or_unavailable";
const INCOMPLETE: &str = "xingshi.migration.save_incomplete";
const UNCERTAIN: &str = "xingshi.migration.save_publication_uncertain";
const CLEANUP_UNRESOLVED: &str = "xingshi.migration.save_cleanup_unresolved";

pub(super) fn publish_encrypted_export(
    parent: &NativeDirectory,
    name: &str,
    reader: &mut impl Read,
    expected_bytes: u64,
    expected_sha256: &str,
    mut check_copy: impl FnMut() -> Result<(), &'static str>,
    check_publish: impl FnOnce() -> Result<(), &'static str>,
) -> Result<u64, &'static str> {
    yichen_file_native::validate_new_name(name).map_err(|_| TARGET_UNAVAILABLE)?;
    check_copy()?;
    let stage_name = format!("xingshi-save-{}.tmp", super::random_id()?);
    let private = parent.create_private_directory(&stage_name).map_err(|_| TARGET_UNAVAILABLE)?;
    let directory_before = private.snapshot().map_err(|_| CLEANUP_UNRESOLVED)?;
    let mut stage = match private.create_staging(STAGE_LEAF) {
        Ok(stage) => stage,
        Err(_) => {
            remove_empty_stage(parent, private, &stage_name, directory_before)?;
            return Err(TARGET_UNAVAILABLE);
        }
    };
    let stage_before = stage.snapshot().map_err(|_| CLEANUP_UNRESOLVED)?;
    let result = (|| {
        let mut buffer = Zeroizing::new([0u8; CHUNK_BYTES]);
        let mut offset = 0;
        while offset < expected_bytes {
            check_copy()?;
            let count = (expected_bytes - offset).min(CHUNK_BYTES as u64) as usize;
            reader.read_exact(&mut buffer[..count]).map_err(|_| INCOMPLETE)?;
            stage.write_range(offset, &buffer[..count]).map_err(|_| INCOMPLETE)?;
            offset += count as u64;
        }
        stage.sync().map_err(|_| INCOMPLETE)?;
        let sealed = stage.snapshot().map_err(|_| INCOMPLETE)?;
        if !same_entity(sealed, stage_before) || sealed.length != expected_bytes {
            return Err(INCOMPLETE);
        }
        let mut digest = Sha256::new();
        offset = 0;
        while offset < sealed.length {
            check_copy()?;
            let bytes = stage.read_range(sealed, offset, (sealed.length - offset).min(CHUNK_BYTES as u64) as u32)
                .map_err(|_| INCOMPLETE)?;
            digest.update(&bytes);
            offset += bytes.len() as u64;
        }
        if hex::encode(digest.finalize()) != expected_sha256 {
            return Err(INCOMPLETE);
        }
        check_publish()?;
        // The chosen filename is a new destination, not permission to replace.
        let published = stage.publish_new_file(parent, name, sealed).map_err(|error| match error {
            NativeError::EffectUncertain => UNCERTAIN,
            _ => TARGET_UNAVAILABLE,
        })?;
        Ok(published.snapshot.length)
    })();

    match result {
        Ok(bytes) => {
            drop(stage);
            // A cleanup error cannot undo a proven publication.
            let _ = remove_empty_stage(parent, private, &stage_name, directory_before);
            Ok(bytes)
        }
        Err(UNCERTAIN) => Err(UNCERTAIN), // Never delete an uncertain final name.
        Err(error) => {
            retire_stage(&private, stage, stage_before, expected_bytes)?;
            remove_empty_stage(parent, private, &stage_name, directory_before)?;
            Err(error)
        }
    }
}

fn same_entity(left: ObjectSnapshot, right: ObjectSnapshot) -> bool {
    left.identity == right.identity && left.creation_time == right.creation_time
}

fn retire_stage(
    private: &NativePrivateDirectory, stage: NativeFile, original: ObjectSnapshot, maximum: u64,
) -> Result<(), &'static str> {
    let current = stage.snapshot().map_err(|_| CLEANUP_UNRESOLVED)?;
    if !same_entity(current, original) {
        return Err(CLEANUP_UNRESOLVED);
    }
    private.consume_live_owned_staging(OsStr::new(STAGE_LEAF), stage, current, maximum)
        .and_then(|mut owned| owned.remove_owned()).map_err(|_| CLEANUP_UNRESOLVED)
}

fn remove_empty_stage(
    parent: &NativeDirectory, private: NativePrivateDirectory, name: &str, original: ObjectSnapshot,
) -> Result<(), &'static str> {
    let current = private.snapshot().map_err(|_| CLEANUP_UNRESOLVED)?;
    if !same_entity(current, original) {
        return Err(CLEANUP_UNRESOLVED);
    }
    drop(private);
    parent.remove_owned_child(OsStr::new(name), current).map_err(|_| CLEANUP_UNRESOLVED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor};

    #[test]
    fn interrupted_encrypted_save_never_claims_final_name_and_can_retry_without_replace() {
        let root = std::env::temp_dir().join(format!("xingshi-save-test-{}", super::super::random_id().unwrap()));
        std::fs::create_dir(&root).unwrap();
        let parent = NativeDirectory::open_trusted(&root).unwrap();
        let bytes = vec![0x5a; CHUNK_BYTES + 31];
        let length = bytes.len() as u64;
        let hash = hex::encode(Sha256::digest(&bytes));
        let name = "original.yxingshi";
        let mut partial = Cursor::new(&bytes[..CHUNK_BYTES]).chain(Interrupted);
        assert_eq!(publish_encrypted_export(&parent, name, &mut partial, length, &hash, || Ok(()), || Ok(())), Err(INCOMPLETE));
        assert!(!root.join(name).exists());
        assert!(std::fs::read_dir(&root).unwrap().next().is_none());
        assert_eq!(publish_encrypted_export(&parent, name, &mut bytes.as_slice(), length, &hash,
            || Ok(()), || Err("scope-revoked")), Err("scope-revoked"));
        assert!(!root.join(name).exists());
        assert_eq!(publish_encrypted_export(&parent, name, &mut bytes.as_slice(), length, &hash, || Ok(()), || Ok(())), Ok(length));
        assert_eq!(std::fs::read(root.join(name)).unwrap(), bytes);
        let other = b"valid different export";
        let other_hash = hex::encode(Sha256::digest(other));
        assert_eq!(publish_encrypted_export(&parent, name, &mut other.as_slice(), other.len() as u64, &other_hash,
            || Ok(()), || Ok(())), Err(TARGET_UNAVAILABLE));
        assert_eq!(std::fs::read(root.join(name)).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    }

    struct Interrupted;
    impl Read for Interrupted {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("simulated storage interruption"))
        }
    }
}
