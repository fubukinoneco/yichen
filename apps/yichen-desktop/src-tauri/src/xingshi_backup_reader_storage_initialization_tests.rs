use super::*;

fn owned_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "yichen-backup-storage-initialization-{}",
        ipc::random_hex(16).unwrap()
    ));
    std::fs::create_dir(&root).unwrap();
    root
}

#[test]
fn first_reader_use_creates_missing_root_without_repair_store_preparation() {
    let root = owned_root();
    let runtime = root.join("Data").join("runtime_state");
    let database = runtime.join("xingshi-backup-reference.sqlite3");
    assert!(!runtime.try_exists().unwrap());
    {
        let state = DesktopBackupReaderState::new(runtime.clone());
        let journal = state.journal().unwrap();
        let repeated = state.journal().unwrap();
        assert!(Arc::ptr_eq(&journal, &repeated));
        assert!(runtime.is_dir());
        assert!(database.is_file());
        assert!(
            !runtime
                .join("xingshi-repair-proposals.sqlite3")
                .try_exists()
                .unwrap()
        );
        journal
            .connection
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO reference_artifacts(reference_id,object_id,leaf,maximum_bytes,retired)
                 VALUES('closed-reference','closed-object','closed-leaf',1,1)",
                [],
            )
            .unwrap();
    }
    {
        let reopened = DesktopBackupReaderState::new(runtime);
        let journal = reopened.journal().unwrap();
        let retired: u64 = journal
            .connection
            .lock()
            .unwrap()
            .query_row(
                "SELECT retired FROM reference_artifacts
                 WHERE reference_id='closed-reference' AND object_id='closed-object'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(retired, 1);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn parent_file_is_not_replaced_or_treated_as_an_available_journal() {
    let root = owned_root();
    let runtime = root.join("runtime_state");
    let original = b"existing synthetic file occupying the journal root";
    std::fs::write(&runtime, original).unwrap();
    {
        let state = DesktopBackupReaderState::new(runtime.clone());
        for _ in 0..2 {
            assert_eq!(
                state.journal().err(),
                Some("xingshi.backup.storage_unavailable")
            );
            assert!(state.journal.lock().unwrap().is_none());
            assert_eq!(std::fs::read(&runtime).unwrap(), original);
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn corrupt_journal_is_retained_and_failed_initialization_is_not_cached() {
    let root = owned_root();
    let runtime = root.join("runtime_state");
    std::fs::create_dir(&runtime).unwrap();
    let database = runtime.join("xingshi-backup-reference.sqlite3");
    let original = b"synthetic corrupt journal, not a SQLite header";
    std::fs::write(&database, original).unwrap();
    {
        let state = DesktopBackupReaderState::new(runtime);
        for _ in 0..2 {
            assert_eq!(
                state.journal().err(),
                Some("xingshi.backup.storage_unavailable")
            );
            assert!(state.journal.lock().unwrap().is_none());
            assert_eq!(std::fs::read(&database).unwrap(), original);
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}
