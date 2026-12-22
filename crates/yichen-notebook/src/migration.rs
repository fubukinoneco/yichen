//! A legacy upgrade is an admitted, verified, per-database transaction, not an installer step.

use std::thread;
use std::time::SystemTime;

use rusqlite::backup::{Backup, StepResult};

use super::*;

const BACKUP_DIR: &str = "pre-v3";
const SPACE_MARGIN: u64 = 32 * 1024 * 1024;
const PAGES_PER_STEP: i32 = 512;

/// The local host binds OS file identity and private storage before this crate writes bytes.
/// `Live` pins the exact existing database and its workspace against replacement (and permits
/// SQLite's own I/O). `Stage` pins a create-new file in a private sibling directory, including
/// private inheritance for any SQLite sidecars. `Snapshot` denies writes and replacement until
/// it is dropped. Publication must flush, move without replacement, and prove the same file at
/// the destination; never remove or overwrite an ambiguous artifact.
pub trait NotebookMigrationFilesystem {
    type Live;
    type Directory;
    type Stage;
    type Snapshot;

    fn pin_live(&self, directory: &Path, filename: &str) -> Result<Self::Live>;
    fn backup_directory(&self, live: &Self::Live, name: &str) -> Result<Self::Directory>;
    fn available_bytes(&self, directory: &Self::Directory) -> Result<u64>;
    fn open_backup(
        &self,
        directory: &Self::Directory,
        name: &str,
    ) -> Result<Option<Self::Snapshot>>;
    fn create_stage(&self, directory: &Self::Directory, name: &str) -> Result<Self::Stage>;
    fn publish_stage(
        &self,
        directory: &Self::Directory,
        stage: Self::Stage,
        staged_name: &str,
        backup_name: &str,
    ) -> Result<Self::Snapshot>;
}

pub(super) fn migration_required() -> NotebookError {
    NotebookError::new("notebook.migration_required")
}

fn backup_conflict() -> NotebookError {
    NotebookError::new("notebook.migration_backup_conflict")
}

fn insufficient_space() -> NotebookError {
    NotebookError::new("notebook.migration_space_insufficient")
}

fn unavailable() -> NotebookError {
    NotebookError::new("notebook.migration_backup_unavailable")
}

fn migration_sql(error: rusqlite::Error) -> NotebookError {
    match error.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DiskFull) => insufficient_space(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
            NotebookError::new("notebook.migration_busy")
        }
        _ => storage(error),
    }
}

pub(super) fn migrate_legacy<F: NotebookMigrationFilesystem, G>(
    directory: &Path,
    scope: &NotebookScope,
    files: &F,
    check_current: impl Fn() -> Result<()>,
    admit: impl FnOnce() -> Result<G>,
) -> Result<()> {
    let live = files.pin_live(directory, DATABASE_NAME)?;
    let source_path = database_path(directory)?;
    let mut connection = Connection::open_with_flags(
        &source_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(migration_sql)?;
    connection
        .busy_timeout(Duration::from_secs(3))
        .map_err(migration_sql)?;
    connection
        .execute_batch("PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF;")
        .map_err(migration_sql)?;
    let mut tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(migration_sql)?;
    let version = match existing_store_version(&tx, scope)? {
        Some(version @ (1 | 2)) => version,
        Some(STORE_VERSION) => return Ok(()), // A competing trusted inspect completed first.
        _ => return Err(corrupt()),
    };
    validate_legacy_schema(&tx, version)?;
    validate_stored_payloads(&tx, version, &check_current)?;
    check_current()?;

    let private_dir = files.backup_directory(&live, BACKUP_DIR)?;
    let backup_path = directory.join(BACKUP_DIR).join(DATABASE_NAME);
    let snapshot = files.open_backup(&private_dir, DATABASE_NAME)?;
    let pages: u64 = tx
        .query_row("PRAGMA page_count", [], |r| r.get(0))
        .map_err(migration_sql)?;
    let page_size: u64 = tx
        .query_row("PRAGMA page_size", [], |r| r.get(0))
        .map_err(migration_sql)?;
    // Allow an independent full copy, rewritten pages and rollback/WAL space. This is only a
    // preflight: the volume can still fill at any point, in which case SQLite aborts the change.
    let multiplier = if snapshot.is_some() { 2 } else { 3 };
    let needed = pages
        .checked_mul(page_size)
        .and_then(|bytes| bytes.checked_mul(multiplier))
        .and_then(|bytes| bytes.checked_add(SPACE_MARGIN))
        .ok_or_else(insufficient_space)?;
    if files.available_bytes(&private_dir)? < needed {
        return Err(insufficient_space());
    }

    let _snapshot = if let Some(snapshot) = snapshot {
        snapshot
    } else {
        let staged_name = stage_name()?;
        let stage = files.create_stage(&private_dir, &staged_name)?;
        let staged_path = directory.join(BACKUP_DIR).join(&staged_name);
        copy_committed(
            &source_path,
            &staged_path,
            scope,
            version,
            pages,
            &check_current,
        )?;
        check_current()?;
        files.publish_stage(&private_dir, stage, &staged_name, DATABASE_NAME)?
    };
    // Only the published snapshot denies writes. Verify that exact copy for both first use and
    // interrupted migrations, then keep the same reader and file pin through commit.
    let frozen = verified_backup(&tx, &backup_path, scope, version)?;
    check_current()?;
    // Avoid being left with an old-format main file that requires an exclusive rollback journal
    // recovery after a process exit. The legacy copy is already complete before the mode switch.
    // It is the only case that drops the original reservation; rebind and recompare after it.
    if journal_mode(&tx)? != "wal" {
        tx.rollback().map_err(migration_sql)?;
        let mode: String = connection
            .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
            .map_err(migration_sql)?;
        if mode != "wal" {
            return Err(NotebookError::new("notebook.migration_busy"));
        }
        tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(migration_sql)?;
        match existing_store_version(&tx, scope)? {
            Some(STORE_VERSION) => return Ok(()),
            Some(current) if current == version => {}
            _ => return Err(backup_conflict()),
        }
        validate_legacy_schema(&tx, version)?;
        compare_content(&tx, &frozen, version, false)?;
        check_current()?;
    }

    // Exact Q1/A25 code can open and check v2 before requesting its write transaction. The
    // legacy names must disappear at commit or a queued legacy writer could then write v3.
    if version == 1 {
        tx.execute_batch("ALTER TABLE checkpoints ADD COLUMN recovery_intent TEXT;")
            .map_err(migration_sql)?;
    }
    tx.execute_batch(
        "ALTER TABLE documents RENAME TO documents_v3;
         ALTER TABLE operations RENAME TO operations_v3;
         ALTER TABLE templates RENAME TO templates_v3;
         ALTER TABLE checkpoints RENAME TO checkpoints_v3;",
    )
    .map_err(migration_sql)?;
    tx.execute(receipt_storage::CREATE_CHUNKS, [])
        .map_err(migration_sql)?;
    compact_receipts(&tx, &frozen, &check_current)?;
    compare_content(&tx, &frozen, version, true)?;
    if tx
        .execute(
            "UPDATE owner SET version=?2 WHERE singleton=1 AND version=?1",
            params![version, STORE_VERSION],
        )
        .map_err(migration_sql)?
        != 1
        || existing_store_version(&tx, scope)? != Some(STORE_VERSION)
    {
        return Err(corrupt());
    }
    let _admission = admit()?;
    tx.commit().map_err(migration_sql)
}

fn stage_name() -> Result<String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let elapsed = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| unavailable())?;
    Ok(format!(
        "staged-{:x}-{:x}-{:x}.sqlite3",
        std::process::id(),
        elapsed.as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn readonly(path: &Path) -> Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(migration_sql)?;
    connection
        .busy_timeout(Duration::from_millis(500))
        .map_err(migration_sql)?;
    connection
        .execute_batch("PRAGMA trusted_schema=OFF;")
        .map_err(migration_sql)?;
    Ok(connection)
}

fn journal_mode(db: &Connection) -> Result<String> {
    db.query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .map_err(migration_sql)
}

fn copy_committed(
    source: &Path,
    stage: &Path,
    scope: &NotebookScope,
    version: u16,
    pages: u64,
    check_current: &impl Fn() -> Result<()>,
) -> Result<()> {
    // SQLite rejects a backup from a connection with an active write transaction. A separate
    // read transaction sees the exact committed image while the IMMEDIATE reservation is held.
    let mut source = readonly(source)?;
    let source = source.transaction().map_err(migration_sql)?;
    if existing_store_version(&source, scope)? != Some(version) {
        return Err(corrupt());
    }
    let mut target = Connection::open_with_flags(
        stage,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(migration_sql)?;
    target
        .busy_timeout(Duration::from_millis(500))
        .map_err(migration_sql)?;
    target
        .execute_batch("PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF;")
        .map_err(migration_sql)?;
    {
        let copy = Backup::new(&source, &mut target).map_err(migration_sql)?;
        let mut pending = pages.div_ceil(PAGES_PER_STEP as u64).saturating_add(1);
        let mut retries = 4;
        loop {
            check_current()?;
            match copy.step(PAGES_PER_STEP).map_err(migration_sql)? {
                StepResult::Done => break,
                StepResult::More if pending > 0 => pending -= 1,
                StepResult::Busy | StepResult::Locked if retries > 0 => {
                    retries -= 1;
                    thread::sleep(Duration::from_millis(50));
                }
                _ => return Err(NotebookError::new("notebook.migration_busy")),
            }
        }
    }
    let mode: String = target
        .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
        .map_err(migration_sql)?;
    if mode != "delete" {
        return Err(unavailable());
    }
    target.close().map_err(|(_, error)| migration_sql(error))
}

fn standalone_reader(path: &Path, scope: &NotebookScope, version: u16) -> Result<Connection> {
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(unavailable)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        match fs::symlink_metadata(path.with_file_name(format!("{filename}{suffix}"))) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(backup_conflict()),
        }
    }
    let db = readonly(path)?;
    if journal_mode(&db)? != "delete" || existing_store_version(&db, scope)? != Some(version) {
        return Err(backup_conflict());
    }
    Ok(db)
}

fn verified_backup(
    live: &Connection,
    path: &Path,
    scope: &NotebookScope,
    version: u16,
) -> Result<Connection> {
    let backup = standalone_reader(path, scope, version)?;
    validate_legacy_schema(&backup, version)?;
    let integrity: String = backup
        .query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))
        .map_err(migration_sql)?;
    if integrity != "ok" {
        return Err(backup_conflict());
    }
    compare_content(live, &backup, version, false)?;
    Ok(backup)
}

// Retain only the known app-owned schema. An unexpected table, index, trigger or view isn't
// silently transformed or activated. Whitespace can differ in databases altered from v1.
fn validate_legacy_schema(db: &Connection, version: u16) -> Result<()> {
    const CHECKPOINT_V1: &str = "CREATE TABLE checkpoints(draft_id TEXT PRIMARY KEY,instance_id TEXT NOT NULL,document_id TEXT NOT NULL,revision INTEGER NOT NULL CHECK(revision>0),base_revision INTEGER,generation INTEGER NOT NULL,payload TEXT NOT NULL)";
    const CHECKPOINT_V2: &str = "CREATE TABLE checkpoints(draft_id TEXT PRIMARY KEY,instance_id TEXT NOT NULL,document_id TEXT NOT NULL,revision INTEGER NOT NULL CHECK(revision>0),base_revision INTEGER,generation INTEGER NOT NULL,payload TEXT NOT NULL,recovery_intent TEXT)";
    let known = [
        (
            "checkpoints",
            if version == 1 {
                CHECKPOINT_V1
            } else {
                CHECKPOINT_V2
            },
        ),
        (
            "checkpoints_instance",
            "CREATE INDEX checkpoints_instance ON checkpoints(instance_id)",
        ),
        (
            "documents",
            "CREATE TABLE documents(id TEXT PRIMARY KEY,title TEXT NOT NULL,kind TEXT NOT NULL,revision INTEGER NOT NULL CHECK(revision>0),updated_at TEXT NOT NULL,payload TEXT NOT NULL)",
        ),
        (
            "operations",
            "CREATE TABLE operations(id TEXT PRIMARY KEY,fingerprint TEXT NOT NULL,result TEXT NOT NULL)",
        ),
        (
            "owner",
            "CREATE TABLE owner(singleton INTEGER PRIMARY KEY CHECK(singleton=1),person TEXT NOT NULL,workspace TEXT NOT NULL,version INTEGER NOT NULL)",
        ),
        (
            "templates",
            "CREATE TABLE templates(id TEXT PRIMARY KEY,revision INTEGER NOT NULL CHECK(revision>0),payload TEXT NOT NULL)",
        ),
    ];
    let mut query = db
        .prepare("SELECT name,sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name")
        .map_err(migration_sql)?;
    let mut rows = query.query([]).map_err(migration_sql)?;
    for (name, sql) in known {
        let row = rows.next().map_err(migration_sql)?.ok_or_else(corrupt)?;
        let actual_name: String = row.get(0).map_err(migration_sql)?;
        let actual_sql: String = row.get(1).map_err(migration_sql)?;
        if actual_name != name
            || !actual_sql
                .bytes()
                .filter(|b| !b.is_ascii_whitespace())
                .eq(sql.bytes().filter(|b| !b.is_ascii_whitespace()))
        {
            return Err(corrupt());
        }
    }
    if rows.next().map_err(migration_sql)?.is_some() {
        return Err(corrupt());
    }
    Ok(())
}

fn compact_receipts(
    tx: &Transaction<'_>,
    backup: &Connection,
    check_current: &impl Fn() -> Result<()>,
) -> Result<()> {
    // Read the stable old copy, not a cursor into the same table being updated.
    let mut legacy = backup.prepare("SELECT rowid,id,result FROM operations WHERE length(CAST(result AS BLOB)) >= ?1 ORDER BY rowid")
        .map_err(migration_sql)?;
    let mut rows = legacy
        .query([receipt_storage::PACK_THRESHOLD as i64])
        .map_err(migration_sql)?;
    let mut update = tx
        .prepare(
            "UPDATE operations_v3 SET result=?1 WHERE rowid=?2 AND id=?3 AND typeof(result)='text'",
        )
        .map_err(migration_sql)?;
    while let Some(row) = rows.next().map_err(migration_sql)? {
        check_current()?;
        let rowid: i64 = row.get(0).map_err(migration_sql)?;
        let id: &str = row
            .get_ref(1)
            .map_err(migration_sql)?
            .as_str()
            .map_err(|_| corrupt())?;
        let raw: &str = row
            .get_ref(2)
            .map_err(migration_sql)?
            .as_str()
            .map_err(|_| corrupt())?;
        if let Some(packed) = receipt_storage::pack_legacy(tx, id, raw)? {
            if update
                .execute(params![packed, rowid, id])
                .map_err(migration_sql)?
                != 1
            {
                return Err(corrupt());
            }
        }
    }
    Ok(())
}

fn compare_content(
    live: &Connection,
    backup: &Connection,
    version: u16,
    converted: bool,
) -> Result<()> {
    for pragma in ["PRAGMA user_version", "PRAGMA application_id"] {
        let value = |db: &Connection| -> Result<i64> {
            db.query_row(pragma, [], |r| r.get(0))
                .map_err(migration_sql)
        };
        if value(live)? != value(backup)? {
            return Err(backup_conflict());
        }
    }
    let checkpoint = if version == 1 {
        "SELECT rowid,*,NULL FROM checkpoints ORDER BY rowid"
    } else {
        "SELECT rowid,* FROM checkpoints ORDER BY rowid"
    };
    let tables = [
        (
            "SELECT rowid,* FROM owner ORDER BY rowid",
            "SELECT rowid,* FROM owner ORDER BY rowid",
            5,
            false,
        ),
        (
            "SELECT rowid,* FROM documents ORDER BY rowid",
            "SELECT rowid,* FROM documents_v3 ORDER BY rowid",
            7,
            false,
        ),
        (
            "SELECT rowid,* FROM templates ORDER BY rowid",
            "SELECT rowid,* FROM templates_v3 ORDER BY rowid",
            4,
            false,
        ),
        (
            checkpoint,
            "SELECT rowid,* FROM checkpoints_v3 ORDER BY rowid",
            9,
            false,
        ),
        (
            "SELECT rowid,* FROM operations ORDER BY rowid",
            "SELECT rowid,* FROM operations_v3 ORDER BY rowid",
            4,
            true,
        ),
    ];
    for (old_query, v3_query, columns, operations) in tables {
        let mut old = backup.prepare(old_query).map_err(migration_sql)?;
        let mut current = live
            .prepare(if converted { v3_query } else { old_query })
            .map_err(migration_sql)?;
        let mut old_rows = old.query([]).map_err(migration_sql)?;
        let mut current_rows = current.query([]).map_err(migration_sql)?;
        loop {
            match (
                old_rows.next().map_err(migration_sql)?,
                current_rows.next().map_err(migration_sql)?,
            ) {
                (None, None) => break,
                (Some(before), Some(after)) => {
                    for index in 0..columns {
                        let before = before.get_ref(index).map_err(migration_sql)?;
                        let after = after.get_ref(index).map_err(migration_sql)?;
                        let equal = if converted && operations && index == columns - 1 {
                            let old_raw = before.as_str().map_err(|_| corrupt())?;
                            old_raw == receipt_storage::decode_raw(live, after)?.as_ref()
                        } else {
                            before == after
                        };
                        if !equal {
                            return Err(backup_conflict());
                        }
                    }
                }
                _ => return Err(backup_conflict()),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests;
