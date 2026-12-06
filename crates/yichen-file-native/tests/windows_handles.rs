#![cfg(windows)]
use std::{
    ffi::OsStr,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use yichen_file_native::{NativeDirectory, NativeError};

fn fixture() -> (PathBuf, NativeDirectory) {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates")
        .parent()
        .expect("workspace")
        .to_path_buf();
    let root = NativeDirectory::open_trusted(&workspace).expect("approved workspace handle");
    let validation = root
        .create_directory(".validation")
        .or_else(|_| root.open_directory(OsStr::new(".validation")))
        .expect("validation");
    let batch = validation
        .create_directory("local-file-management-20261005")
        .or_else(|_| validation.open_directory(OsStr::new("local-file-management-20261005")))
        .expect("approved batch");
    let name = format!(
        "native-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    );
    let directory = batch.create_directory(&name).expect("fixture");
    let path = workspace
        .join(".validation")
        .join("local-file-management-20261005")
        .join(name);
    assert!(
        path.starts_with(
            workspace
                .join(".validation")
                .join("local-file-management-20261005")
        )
    );
    (path, directory)
}

#[test]
fn create_new_never_truncates_and_handle_rename_is_non_overwriting() {
    let (path, directory) = fixture();
    let mut file = directory.create_file("source.txt").expect("create source");
    file.write_range(0, b"source bytes").expect("write");
    let before = file.snapshot().expect("identity");
    assert!(matches!(
        directory.create_file("source.txt"),
        Err(NativeError::Conflict)
    ));
    assert_eq!(
        file.read_range(before, 0, 12).expect("read unchanged"),
        b"source bytes"
    );
    let target = directory.create_file("exists.txt").expect("target");
    drop(target);
    assert!(file.rename_to(&directory, "exists.txt").is_err());
    let renamed = file
        .rename_to(&directory, "renamed.txt")
        .expect("handle-relative rename");
    assert_eq!(renamed.identity, before.identity);
    assert!(!path.join("source.txt").exists());
    assert!(path.join("renamed.txt").is_file());
}

#[test]
fn final_handle_and_parent_binding_block_external_replacement() {
    let (path, directory) = fixture();
    let child = directory.create_directory("child").expect("child");
    let mut file = child.create_file("locked.txt").expect("file");
    file.write_range(0, b"locked").expect("write");
    assert!(std::fs::rename(path.join("child"), path.join("replaced")).is_err());
    assert!(std::fs::write(path.join("child/locked.txt"), b"changed").is_err());
    let snapshot = file.snapshot().expect("snapshot");
    assert_eq!(
        file.read_range(snapshot, 0, 6).expect("same object"),
        b"locked"
    );
}

#[test]
fn staged_writer_keeps_the_created_file_and_ancestor_bound_until_finish() {
    let (path, directory) = fixture();
    let child = directory.create_directory("candidate").expect("candidate");
    let mut writer = child
        .create_staged_file_writer("member.bin", 6)
        .expect("new stage");
    assert!(matches!(
        child.create_staged_file_writer("member.bin", 6),
        Err(NativeError::Conflict)
    ));
    drop(child);
    let parent = path.join("candidate");
    let member = parent.join("member.bin");
    writer.write_chunk(b"abc").expect("first chunk");
    assert!(std::fs::write(&member, b"external write").is_err());
    assert!(std::fs::rename(&member, parent.join("replaced.bin")).is_err());
    assert!(std::fs::rename(&parent, path.join("replaced")).is_err());
    writer.write_chunk(b"def").expect("last chunk");
    writer.finish().expect("sync and close the original handle");
    let closed = parent.join("closed.bin");
    std::fs::rename(member, &closed).expect("writer closed before reporting completion");
    assert_eq!(std::fs::read(closed).expect("durable bytes"), b"abcdef");
}

#[test]
fn staged_writer_refuses_short_and_overflowed_members_and_finishes_empty_ones() {
    let (path, directory) = fixture();
    assert!(matches!(
        directory.create_staged_file_writer("too-large.bin", u64::MAX),
        Err(NativeError::LimitExceeded)
    ));
    assert!(!path.join("too-large.bin").exists());
    let mut short = directory.create_staged_file_writer("short.bin", 2).unwrap();
    short.write_chunk(b"a").unwrap();
    assert_eq!(short.finish(), Err(NativeError::LimitExceeded));

    let mut overflow = directory.create_staged_file_writer("overflow.bin", 1).unwrap();
    overflow.write_chunk(b"a").unwrap();
    assert_eq!(overflow.write_chunk(b"b"), Err(NativeError::LimitExceeded));
    assert_eq!(overflow.finish(), Err(NativeError::EffectUncertain));
    assert_eq!(std::fs::read(path.join("overflow.bin")).unwrap(), b"a");

    directory.create_staged_file_writer("empty.bin", 0).unwrap().finish().unwrap();
    assert_eq!(std::fs::metadata(path.join("empty.bin")).unwrap().len(), 0);
}

#[test]
fn hardlinks_and_junctions_are_rejected_without_following() {
    let (path, directory) = fixture();
    drop(directory.create_file("one.txt").expect("file"));
    std::fs::hard_link(path.join("one.txt"), path.join("two.txt")).expect("fixture hardlink");
    assert!(matches!(
        directory.open_file(OsStr::new("one.txt"), false),
        Err(NativeError::UnsafeObject)
    ));
    assert!(directory.create_staged_file_writer("one.txt", 10).is_err());
    let target = directory.create_directory("target").expect("target");
    drop(target);
    let result = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(path.join("junction"))
        .arg(path.join("target"))
        .output()
        .expect("junction helper");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(matches!(
        directory.open_directory(OsStr::new("junction")),
        Err(NativeError::UnsafeObject)
    ));
    assert!(directory.create_staged_file_writer("junction", 10).is_err());
    assert_eq!(std::fs::metadata(path.join("two.txt")).unwrap().len(), 0);
}

#[test]
fn owner_only_recycle_directory_preserves_object_and_excludes_overwrite() {
    let (_path, directory) = fixture();
    let recycle = directory
        .create_private_directory("private")
        .expect("private DACL");
    let identity = recycle.identity().expect("identity");
    drop(recycle);
    let recycle = directory
        .open_private_directory(OsStr::new("private"), identity)
        .expect("revalidate DACL");
    let mut file = directory.create_file("delete.txt").expect("source");
    file.write_range(0, b"recycled").expect("source bytes");
    let before = file.snapshot().expect("source identity");
    let after = recycle.receive(&file, "receipt-1").expect("actual recycle");
    assert_eq!(after.identity, before.identity);
    assert_eq!(
        file.read_range(after, 0, 8).expect("same bytes"),
        b"recycled"
    );
    assert!(
        directory
            .open_file(OsStr::new("delete.txt"), false)
            .is_err()
    );
}

#[test]
fn private_cleanup_failure_retains_original_handle_for_exact_entity_retry() {
    let (path, directory) = fixture();
    let private = directory
        .create_private_directory("private-cleanup-retry")
        .expect("private owner");
    let mut file = private
        .create_private_staging("owned.bin", 4096)
        .expect("new owned entity");
    let before = file.snapshot().expect("original entity");
    drop(private.create_staging("unrelated.bin").expect("unrelated"));
    let owned_path = path.join("private-cleanup-retry/owned.bin");
    let permissions = std::fs::metadata(&owned_path)
        .expect("fixture metadata")
        .permissions();
    let mut read_only = permissions.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(&owned_path, read_only).expect("inject native delete refusal");
    assert_eq!(file.try_remove_owned(), Err(NativeError::EffectUncertain));
    assert_eq!(
        file.snapshot().expect("retained original handle").identity,
        before.identity
    );
    assert!(std::fs::rename(&owned_path, path.join("replacement.bin")).is_err());
    std::fs::set_permissions(&owned_path, permissions).expect("remove only fixture refusal");
    file.try_remove_owned()
        .expect("retry through retained original handle");
    drop(file);
    assert!(!owned_path.exists());
    assert!(path.join("private-cleanup-retry/unrelated.bin").exists());
}

#[test]
fn private_staging_standard_io_is_bounded_and_cleanup_is_exact_entity_only() {
    use std::io::{Read, Seek, SeekFrom, Write};
    let (path, directory) = fixture();
    let private = directory
        .create_private_directory("private-stdio")
        .expect("owner-only private");
    let mut file = private
        .create_private_staging("owned-work.bin", 2_097_160)
        .expect("new work capability");
    let other = private
        .create_staging("unrelated.bin")
        .expect("unrelated entity");
    drop(other);
    let bytes = vec![0x35; 2_097_152];
    assert_eq!(file.write(&bytes).expect("one bounded write"), 1_048_576);
    file.write_all(&bytes[1_048_576..])
        .expect("standard write_all chunking");
    file.seek(SeekFrom::End(0)).expect("bounded current length");
    file.write_all(b"eight123").expect("maximum length");
    assert_eq!(
        file.write(b"overflow").expect_err("size budget").kind(),
        std::io::ErrorKind::InvalidInput
    );
    assert!(file.seek(SeekFrom::Start(2_097_161)).is_err());
    assert!(file.seek(SeekFrom::Current(i64::MIN)).is_err());
    file.flush().expect("explicit durability boundary");
    let before = file.snapshot().expect("original identity");
    file.seek(SeekFrom::Start(0)).expect("rewind");
    let mut large = vec![0; 2_097_152];
    assert_eq!(file.read(&mut large).expect("one bounded read"), 1_048_576);
    assert_eq!(&large[..1_048_576], &bytes[..1_048_576]);
    file.seek(SeekFrom::End(-8)).expect("bounded suffix");
    let mut suffix = [0u8; 8];
    file.read_exact(&mut suffix).expect("suffix bytes");
    assert_eq!(&suffix, b"eight123");
    assert_eq!(
        file.snapshot().expect("same entity").identity,
        before.identity
    );
    assert!(
        std::fs::rename(
            path.join("private-stdio/owned-work.bin"),
            path.join("replacement.bin")
        )
        .is_err()
    );
    file.remove_owned().expect("retire only FILE_CREATE entity");
    assert!(!path.join("private-stdio/owned-work.bin").exists());
    assert!(path.join("private-stdio/unrelated.bin").exists());
    assert!(path.join("private-stdio").is_dir());
    assert!(matches!(
        private.create_private_staging("unrelated.bin", 1024),
        Err(NativeError::Conflict)
    ));
}

#[test]
fn one_layer_listing_does_not_open_descendants() {
    let (_path, directory) = fixture();
    let child = directory.create_directory("child").expect("child");
    drop(child.create_directory("unentered").expect("grandchild"));
    drop(child);
    drop(directory.create_file("visible.txt").expect("file"));
    let (names, more) = directory.list_page(0, 256).expect("one-layer listing");
    assert!(!more);
    assert_eq!(names.len(), 2);
    assert!(names.iter().all(|name| name != "unentered"));
}
