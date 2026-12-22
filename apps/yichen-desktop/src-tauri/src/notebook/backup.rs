use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use yichen_file_native::{
    NativeDirectory, NativeError, NativeFile, NativePrivateCopyDirectory, ObjectSnapshot,
    WindowsCapacityNamespace, validate_new_name,
};
use yichen_notebook::{NotebookError, NotebookMigrationFilesystem};

type Result<T> = std::result::Result<T, NotebookError>;

pub(super) struct DesktopNotebookBackupFiles;

pub(super) struct LiveNotebook {
    directory: NativeDirectory,
    path: PathBuf,
    _file: File,
}

pub(super) struct BackupDirectory {
    native: NativePrivateCopyDirectory,
    path: PathBuf,
}

pub(super) struct StagedBackup {
    file: File,
    initial: ObjectSnapshot,
}

impl NotebookMigrationFilesystem for DesktopNotebookBackupFiles {
    type Live = LiveNotebook;
    type Directory = BackupDirectory;
    type Stage = StagedBackup;
    type Snapshot = NativeFile;

    fn pin_live(&self, directory: &Path, filename: &str) -> Result<Self::Live> {
        validate_new_name(filename).map_err(native_error)?;
        let owner = NativeDirectory::open_trusted(directory).map_err(native_error)?;
        let file = pin_for_sqlite(&directory.join(filename), false)?;
        Ok(LiveNotebook {
            directory: owner,
            path: directory.to_owned(),
            _file: file,
        })
    }

    fn backup_directory(&self, live: &Self::Live, name: &str) -> Result<Self::Directory> {
        validate_new_name(name).map_err(native_error)?;
        let directory = match live.directory.open_private_copy_directory(OsStr::new(name)) {
            Ok(directory) => directory,
            Err(NativeError::NotFound) => live
                .directory
                .create_private_copy_directory(name)
                .map_err(native_error)?,
            Err(error) => return Err(native_error(error)),
        };
        // SQLite creates its own sidecars; both the inherited ACL and their default owner
        // must already be private before the first copied page can be written.
        directory.verify_for_inheritance().map_err(native_error)?;
        Ok(BackupDirectory {
            native: directory,
            path: live.path.join(name),
        })
    }

    fn available_bytes(&self, directory: &Self::Directory) -> Result<u64> {
        let space = directory
            .native
            .directory()
            .available_to_caller_space()
            .map_err(native_error)?;
        if !matches!(
            space.namespace,
            WindowsCapacityNamespace::LocalVolume { .. }
        ) {
            return Err(backup_conflict());
        }
        Ok(space.available_to_caller)
    }

    fn open_backup(
        &self,
        directory: &Self::Directory,
        name: &str,
    ) -> Result<Option<Self::Snapshot>> {
        validate_new_name(name).map_err(native_error)?;
        directory.native.verify().map_err(native_error)?;
        reject_sidecars(&directory.path, name)?;
        let native = directory.native.directory();
        let file = match native.open_file(OsStr::new(name), false) {
            Ok(file) => file,
            Err(NativeError::NotFound) => return Ok(None),
            Err(error) => return Err(native_error(error)),
        };
        let before = file.snapshot().map_err(native_error)?;
        let private = native
            .verify_private_copy_child(OsStr::new(name), false)
            .map_err(native_error)?;
        let regular = pin_for_sqlite(&directory.path.join(name), false)?;
        if before != private || before != file.snapshot().map_err(native_error)? {
            return Err(backup_conflict());
        }
        drop(regular);
        Ok(Some(file))
    }

    fn create_stage(&self, directory: &Self::Directory, name: &str) -> Result<Self::Stage> {
        validate_new_name(name).map_err(native_error)?;
        directory
            .native
            .verify_for_inheritance()
            .map_err(native_error)?;
        reject_sidecars(&directory.path, name)?;
        let file = pin_for_sqlite(&directory.path.join(name), true)?;
        let initial = directory
            .native
            .directory()
            .verify_private_copy_child(OsStr::new(name), false)
            .map_err(native_error)?;
        if initial.length != 0 {
            return Err(backup_conflict());
        }
        Ok(StagedBackup { file, initial })
    }

    fn publish_stage(
        &self,
        directory: &Self::Directory,
        stage: Self::Stage,
        staged_name: &str,
        backup_name: &str,
    ) -> Result<Self::Snapshot> {
        validate_new_name(staged_name).map_err(native_error)?;
        validate_new_name(backup_name).map_err(native_error)?;
        directory.native.verify().map_err(native_error)?;
        reject_sidecars(&directory.path, staged_name)?;
        reject_sidecars(&directory.path, backup_name)?;
        check_regular_file(&stage.file)?;
        stage.file.sync_all().map_err(io_error)?;
        drop(stage.file);
        let native = directory.native.directory();
        let before = native
            .verify_private_copy_child(OsStr::new(staged_name), false)
            .map_err(native_error)?;
        if before.identity != stage.initial.identity
            || before.creation_time != stage.initial.creation_time
            || before.length == 0
        {
            return Err(backup_conflict());
        }
        yichen_webview_native::durable_move(
            &directory.path.join(staged_name),
            &directory.path.join(backup_name),
            false,
        )
        .map_err(io_error)?;
        let backup = self
            .open_backup(directory, backup_name)?
            .ok_or_else(backup_conflict)?;
        let after = backup.snapshot().map_err(native_error)?;
        if after.identity != before.identity
            || after.creation_time != before.creation_time
            || after.last_write_time != before.last_write_time
            || after.length != before.length
        {
            return Err(backup_conflict());
        }
        Ok(backup)
    }
}

fn pin_for_sqlite(path: &Path, create_new: bool) -> Result<File> {
    const SHARE_READ_WRITE: u32 = 0x0000_0003;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    // Pin the final component against deletion/rename but share data I/O with SQLite.
    let file = OpenOptions::new()
        .read(true)
        .write(create_new)
        .create_new(create_new)
        .share_mode(SHARE_READ_WRITE)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)
        .map_err(io_error)?;
    check_regular_file(&file)?;
    Ok(file)
}

fn check_regular_file(file: &File) -> Result<()> {
    const DIRECTORY_OR_REPARSE: u64 = 0x0000_0410;
    let attributes = winapi_util::file::information(file).map_err(io_error)?;
    if attributes.file_attributes() & DIRECTORY_OR_REPARSE != 0
        || !winapi_util::file::typ(file).map_err(io_error)?.is_disk()
        || attributes.number_of_links() != 1
        || attributes.file_index() == 0
    {
        return Err(backup_conflict());
    }
    Ok(())
}

fn reject_sidecars(directory: &Path, name: &str) -> Result<()> {
    for suffix in ["-wal", "-shm", "-journal"] {
        match fs::symlink_metadata(directory.join(format!("{name}{suffix}"))) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(backup_conflict()),
        }
    }
    Ok(())
}

fn backup_conflict() -> NotebookError {
    NotebookError::new("notebook.migration_backup_conflict")
}

fn io_error(error: io::Error) -> NotebookError {
    match error.raw_os_error() {
        Some(39 | 112) => NotebookError::new("notebook.migration_space_insufficient"),
        Some(80 | 183) => backup_conflict(),
        _ => NotebookError::new("notebook.migration_backup_unavailable"),
    }
}

fn native_error(error: NativeError) -> NotebookError {
    match error {
        NativeError::InvalidName
        | NativeError::Conflict
        | NativeError::UnsafeObject
        | NativeError::VersionConflict
        | NativeError::UnsupportedIdentityProfile => backup_conflict(),
        _ => NotebookError::new("notebook.migration_backup_unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use rusqlite::{Connection, params};
    use serde_json::json;
    use yichen_notebook::{NotebookScope, NotebookStore};

    use super::*;

    fn old_fixture() -> (NotebookStore, NotebookScope, PathBuf) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let scratch =
            PathBuf::from(std::env::var_os("YICHEN_ARTIFACT_OUTPUT").expect("managed scratch"))
                .canonicalize()
                .unwrap();
        let project = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .unwrap();
        assert!(scratch.starts_with(project.join(".tmp/managed-runs")));
        let root = scratch.join(format!(
            "desktop-notebook-backup-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let person = "c".repeat(64);
        let workspace = "d".repeat(32);
        let directory = root.join(&person).join("modules/notebook").join(&workspace);
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("notebook.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE owner(singleton INTEGER PRIMARY KEY CHECK(singleton=1),person TEXT NOT NULL,workspace TEXT NOT NULL,version INTEGER NOT NULL);
             CREATE TABLE documents(id TEXT PRIMARY KEY,title TEXT NOT NULL,kind TEXT NOT NULL,revision INTEGER NOT NULL CHECK(revision>0),updated_at TEXT NOT NULL,payload TEXT NOT NULL);
             CREATE TABLE operations(id TEXT PRIMARY KEY,fingerprint TEXT NOT NULL,result TEXT NOT NULL);
             CREATE TABLE templates(id TEXT PRIMARY KEY,revision INTEGER NOT NULL CHECK(revision>0),payload TEXT NOT NULL);
             CREATE TABLE checkpoints(draft_id TEXT PRIMARY KEY,instance_id TEXT NOT NULL,document_id TEXT NOT NULL,revision INTEGER NOT NULL CHECK(revision>0),base_revision INTEGER,generation INTEGER NOT NULL,payload TEXT NOT NULL,recovery_intent TEXT);
             CREATE INDEX checkpoints_instance ON checkpoints(instance_id);",
        ).unwrap();
        db.execute(
            "INSERT INTO owner VALUES(1,?1,?2,2)",
            params![person, workspace],
        )
        .unwrap();
        let document = json!({"id":"record","title":"Old native fixture","kind":"paged","revision":1,"updatedAt":"2026-12-20T06:00:00.000Z",
            "page":{},"content":{"header":[],"main":[{"value":"\u{7528}\u{1f602}".repeat(20_000)}],"footer":[]},"leaves":[]});
        db.execute(
            "INSERT INTO documents VALUES('record','Old native fixture','paged',1,?1,?2)",
            params![document["updatedAt"].as_str(), document.to_string()],
        )
        .unwrap();
        db.execute("INSERT INTO operations VALUES('legacy-key','fixture-fingerprint',?1)", [json!({"document":document,"receipt":{
            "operation_id":"legacy-key","document_id":"record","revision":1,"updated_at":document["updatedAt"]}}).to_string()]).unwrap();
        drop(db);
        (
            NotebookStore::new(root).unwrap(),
            NotebookScope::new(&person, &workspace).unwrap(),
            path,
        )
    }

    fn version(path: &Path) -> u16 {
        let db =
            Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        db.query_row("SELECT version FROM owner WHERE singleton=1", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    #[test]
    #[ignore = "requires workspace-managed local NTFS and actual owner-only Windows ACLs"]
    fn private_backup_is_bound_and_reused_then_the_native_v3_owner_reopens() {
        let (store, scope, live_path) = old_fixture();
        let files = DesktopNotebookBackupFiles;
        let directory = live_path.parent().unwrap();
        let backup_path = directory.join("pre-v3/notebook.sqlite3");
        assert_eq!(
            store.inspect(&scope).unwrap_err().code,
            "notebook.migration_required"
        );
        assert!(!backup_path.exists());
        let denied = store.inspect_guarded(
            &scope,
            &files,
            || Ok(()),
            || Err::<(), _>(NotebookError::new("test.admission_denied")),
        );
        assert_eq!(denied.unwrap_err().code, "test.admission_denied");
        assert_eq!(version(&live_path), 2);
        assert_eq!(version(&backup_path), 2);
        assert!(reject_sidecars(backup_path.parent().unwrap(), "notebook.sqlite3").is_ok());
        let snapshot = fs::read(&backup_path).unwrap();
        let live = files.pin_live(directory, "notebook.sqlite3").unwrap();
        let cold = files.backup_directory(&live, "pre-v3").unwrap();
        let pin = files
            .open_backup(&cold, "notebook.sqlite3")
            .unwrap()
            .unwrap();
        let original_identity = pin.snapshot().unwrap().identity;
        assert!(OpenOptions::new().write(true).open(&backup_path).is_err());
        drop(pin);

        store
            .inspect_guarded(&scope, &files, || Ok(()), || Ok(()))
            .unwrap();
        assert_eq!(version(&live_path), 3);
        let current = files
            .open_backup(&cold, "notebook.sqlite3")
            .unwrap()
            .unwrap()
            .snapshot()
            .unwrap();
        assert_eq!(current.identity, original_identity);
        assert_eq!(fs::read(&backup_path).unwrap(), snapshot);
        let receipt = store.operation(&scope, "legacy-key").unwrap().unwrap();
        assert_eq!(receipt["receipt"]["revision"], 1);
        assert_eq!(
            receipt["document"],
            store.get(&scope, "record").unwrap().unwrap()
        );
    }

    #[test]
    #[ignore = "requires workspace-managed local NTFS and actual owner-only Windows ACLs"]
    fn unproved_backup_directory_and_live_file_alias_refuse_without_writes() {
        let (store, scope, live_path) = old_fixture();
        let files = DesktopNotebookBackupFiles;
        let directory = live_path.parent().unwrap();
        let unproved = directory.join("pre-v3");
        fs::create_dir(&unproved).unwrap();
        let refuse = || store.inspect_guarded(&scope, &files, || Ok(()), || Ok(()));
        assert_eq!(
            refuse().unwrap_err().code,
            "notebook.migration_backup_conflict"
        );
        assert_eq!(version(&live_path), 2);
        assert_eq!(fs::read_dir(&unproved).unwrap().count(), 0);

        let (store, scope, live_path) = old_fixture();
        let alias = live_path.with_file_name("other-name.sqlite3");
        fs::hard_link(&live_path, &alias).unwrap();
        assert_eq!(
            store
                .inspect_guarded(&scope, &files, || Ok(()), || Ok(()))
                .unwrap_err()
                .code,
            "notebook.migration_backup_conflict"
        );
        assert_eq!(version(&alias), 2);
        assert!(!live_path.parent().unwrap().join("pre-v3").exists());
    }
}
