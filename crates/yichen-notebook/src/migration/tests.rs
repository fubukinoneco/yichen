use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

const TIME: &str = "2026-12-20T06:00:00.000Z";
const CHILD_ROOT: &str = "YICHEN_NOTEBOOK_MIGRATION_CHILD_ROOT";
const CHILD_COMMIT: &str = "YICHEN_NOTEBOOK_MIGRATION_CHILD_COMMIT";

// Tests of the SQLite protocol use a fake local filesystem port. The Desktop tests use the
// real Windows implementation and additionally exercise native identity and ACL checks.
pub(crate) struct LocalFiles {
    bytes: u64,
    published: Cell<u32>,
    before_freeze: Option<fn(&Path)>,
}

impl LocalFiles {
    pub(crate) fn unlimited() -> Self {
        Self {
            bytes: u64::MAX,
            published: Cell::new(0),
            before_freeze: None,
        }
    }
}

impl NotebookMigrationFilesystem for LocalFiles {
    type Live = PathBuf;
    type Directory = PathBuf;
    type Stage = File;
    type Snapshot = File;

    fn pin_live(&self, dir: &Path, filename: &str) -> Result<PathBuf> {
        File::open(dir.join(filename)).map_err(|_| unavailable())?;
        Ok(dir.to_owned())
    }

    fn backup_directory(&self, live: &PathBuf, name: &str) -> Result<PathBuf> {
        let dir = live.join(name);
        fs::create_dir_all(&dir).map_err(|_| unavailable())?;
        Ok(dir)
    }

    fn available_bytes(&self, _directory: &PathBuf) -> Result<u64> {
        Ok(self.bytes)
    }

    fn open_backup(&self, directory: &PathBuf, name: &str) -> Result<Option<File>> {
        match File::open(directory.join(name)) {
            Ok(file) => Ok(Some(file)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(unavailable()),
        }
    }

    fn create_stage(&self, directory: &PathBuf, name: &str) -> Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(directory.join(name))
            .map_err(|_| unavailable())
    }

    fn publish_stage(
        &self,
        directory: &PathBuf,
        stage: File,
        staged: &str,
        target: &str,
    ) -> Result<File> {
        if let Some(change) = self.before_freeze {
            change(&directory.join(staged));
        }
        stage.sync_all().map_err(|_| unavailable())?;
        drop(stage);
        let target = directory.join(target);
        if target.exists() {
            return Err(backup_conflict());
        }
        fs::rename(directory.join(staged), &target).map_err(|_| unavailable())?;
        self.published.set(self.published.get() + 1);
        File::open(target).map_err(|_| unavailable())
    }
}

pub(crate) fn managed_scratch() -> PathBuf {
    let scratch = PathBuf::from(
        std::env::var_os("YICHEN_ARTIFACT_OUTPUT").expect("use the artifact manager"),
    )
    .canonicalize()
    .unwrap();
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    assert!(scratch.starts_with(workspace.join(".tmp/managed-runs")));
    scratch
}

pub(crate) fn fixture_root(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base = if std::env::var_os("YICHEN_ARTIFACT_OUTPUT").is_some() {
        managed_scratch()
    } else {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.notebook-build/notebook-protocol-tests")
    };
    base.join(format!(
        "notebook-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

struct Fixture {
    store: NotebookStore,
    scope: NotebookScope,
    root: PathBuf,
    path: PathBuf,
}

impl Fixture {
    fn new(label: &str) -> Self {
        Self::at(fixture_root(label))
    }

    fn at(root: PathBuf) -> Self {
        let scope = NotebookScope::new("a".repeat(64), "b".repeat(32)).unwrap();
        let store = NotebookStore::new(root.clone()).unwrap();
        let path = store.workspace_directory(&scope).join(DATABASE_NAME);
        Self {
            store,
            scope,
            root,
            path,
        }
    }

    fn backup(&self) -> PathBuf {
        self.path
            .parent()
            .unwrap()
            .join(BACKUP_DIR)
            .join(DATABASE_NAME)
    }

    fn seed(&self, version: u16) -> (NotebookCommitRequest, String) {
        fs::create_dir_all(self.path.parent().unwrap()).unwrap();
        let db = Connection::open(&self.path).unwrap();
        // SQL shape from the sealed notebook owner (V1 uses the checkpoint without intent).
        db.execute_batch(
            "PRAGMA user_version=17; PRAGMA application_id=23117;
             CREATE TABLE owner(singleton INTEGER PRIMARY KEY CHECK(singleton=1),person TEXT NOT NULL,workspace TEXT NOT NULL,version INTEGER NOT NULL);
             CREATE TABLE documents(id TEXT PRIMARY KEY,title TEXT NOT NULL,kind TEXT NOT NULL,revision INTEGER NOT NULL CHECK(revision>0),updated_at TEXT NOT NULL,payload TEXT NOT NULL);
             CREATE TABLE operations(id TEXT PRIMARY KEY,fingerprint TEXT NOT NULL,result TEXT NOT NULL);
             CREATE TABLE templates(id TEXT PRIMARY KEY,revision INTEGER NOT NULL CHECK(revision>0),payload TEXT NOT NULL);
             CREATE TABLE checkpoints(draft_id TEXT PRIMARY KEY,instance_id TEXT NOT NULL,document_id TEXT NOT NULL,revision INTEGER NOT NULL CHECK(revision>0),base_revision INTEGER,generation INTEGER NOT NULL,payload TEXT NOT NULL);
             CREATE INDEX checkpoints_instance ON checkpoints(instance_id);",
        ).unwrap();
        if version == 2 {
            db.execute_batch(
                "ALTER TABLE checkpoints ADD COLUMN recovery_intent TEXT; PRAGMA journal_mode=WAL;",
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO owner VALUES(1,?1,?2,?3)",
            params![self.scope.owner_person_id, self.scope.workspace_id, version],
        )
        .unwrap();
        let request = NotebookCommitRequest {
            scope_token: NotebookScopeToken {
                owner_person_id: self.scope.owner_person_id.clone(),
                workspace_id: self.scope.workspace_id.clone(),
                auth_epoch: "fixture".into(),
            },
            operation_id: "recorded-key".into(),
            document_id: "old-note".into(),
            expected_revision: None,
            document: json!({"id":"old-note", "title":"Legacy", "kind":"paged", "revision":0,"updatedAt":"",
                "page":{},"content":{"header":[],"main":[{"value":"\u{5b57}\u{1d11e}XY".repeat(18_000)}],"footer":[]},"leaves":[],"extension":{"sentinel":true}}),
            draft_id: None,
            draft_generation: None,
        };
        let mut document = request.document.clone();
        document["revision"] = json!(1);
        document["updatedAt"] = json!(TIME);
        let old = format!(
            "\n{} ",
            json!({"document":document,"receipt":{"operation_id":request.operation_id,
            "document_id":request.document_id,"revision":1,"updated_at":TIME}})
        );
        db.execute("INSERT INTO documents(rowid,id,title,kind,revision,updated_at,payload) VALUES(49,'old-note','Legacy','paged',1,?1,?2)", params![TIME, format!("  {document}\n")]).unwrap();
        db.execute(
            "INSERT INTO operations(rowid,id,fingerprint,result) VALUES(79,?1,?2,?3)",
            params![
                request.operation_id,
                commit_fingerprint(&request).unwrap(),
                old
            ],
        )
        .unwrap();
        db.execute("INSERT INTO templates(rowid,id,revision,payload) VALUES(44,'old-template',2,?1)", [r#" {"id":"old-template","name":"Existing","content":{"blocks":[1]},"extra":["kept"]} "#]).unwrap();
        db.execute("INSERT INTO checkpoints(rowid,draft_id,instance_id,document_id,revision,base_revision,generation,payload) VALUES(77,'old-draft','old-instance','old-note',4,1,8,?1)", [format!("  {}\n",request.document)]).unwrap();
        (request, old)
    }

    fn migrate(&self, files: &LocalFiles) -> Result<()> {
        self.store
            .inspect_guarded(&self.scope, files, || Ok(()), || Ok(()))
    }

    fn state(&self) -> (u16, String) {
        let db = readonly(&self.path).unwrap();
        (
            existing_store_version(&db, &self.scope).unwrap().unwrap(),
            journal_mode(&db).unwrap(),
        )
    }
}

#[test]
fn legacy_owner_is_not_writable_without_trusted_inspect_and_cold_copy() {
    let fixture = Fixture::new("v2-rollback-at-admission");
    let (request, old_raw) = fixture.seed(2);
    assert_eq!(
        fixture.store.inspect(&fixture.scope).unwrap_err(),
        migration_required()
    );
    assert_eq!(
        fixture
            .store
            .commit(&fixture.scope, request.clone(), 1)
            .unwrap_err(),
        migration_required()
    );
    assert!(!fixture.backup().exists());

    let files = LocalFiles::unlimited();
    let denied = fixture.store.inspect_guarded(
        &fixture.scope,
        &files,
        || Ok(()),
        || Err::<(), _>(NotebookError::new("test.scope_revoked")),
    );
    assert_eq!(denied.unwrap_err().code, "test.scope_revoked");
    assert_eq!(fixture.state().0, 2);
    assert_eq!(files.published.get(), 1);
    let exact_backup = fs::read(fixture.backup()).unwrap();
    let old = standalone_reader(&fixture.backup(), &fixture.scope, 2).unwrap();
    let old_receipt: String = old
        .query_row("SELECT result FROM operations WHERE rowid=79", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(old_receipt, old_raw);
    drop(old);

    fixture.migrate(&files).unwrap();
    assert_eq!(fixture.state().0, STORE_VERSION);
    assert_eq!(
        files.published.get(),
        1,
        "verified cold copy is reused, not replaced"
    );
    assert_eq!(fs::read(fixture.backup()).unwrap(), exact_backup);
    let result = fixture.store.commit(&fixture.scope, request, 9).unwrap();
    assert_eq!(
        serde_json::to_value(result).unwrap(),
        parse(&old_raw).unwrap()
    );
    let db = readonly(&fixture.path).unwrap();
    let (kind, rowid): (String, i64) = db
        .query_row("SELECT typeof(result),rowid FROM operations_v3", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((kind.as_str(), rowid), ("blob", 79));
    assert_eq!(
        fixture.store.templates(&fixture.scope).unwrap()[0].template["extra"],
        json!(["kept"])
    );
    assert_eq!(
        fixture
            .store
            .checkpoints(&fixture.scope, "old-instance")
            .unwrap()[0]
            .generation,
        8
    );
}

#[test]
fn changed_staging_image_cannot_replace_a_wal_history_receipt() {
    let fixture = Fixture::new("changed-before-freeze");
    let (_, original) = fixture.seed(2);
    Connection::open(&fixture.path)
        .unwrap()
        .execute_batch("PRAGMA journal_mode=WAL;")
        .unwrap();
    let files = LocalFiles {
        before_freeze: Some(|path| {
            let db = Connection::open(path).unwrap();
            assert_eq!(
                db.execute(
                    "UPDATE operations SET result=replace(result,'XY','AB') WHERE rowid=79",
                    [],
                )
                .unwrap(),
                1
            );
        }),
        ..LocalFiles::unlimited()
    };
    let receipt = |path: &Path| -> String {
        readonly(path)
            .unwrap()
            .query_row("SELECT result FROM operations WHERE rowid=79", [], |row| {
                row.get(0)
            })
            .unwrap()
    };
    assert_eq!(fixture.migrate(&files).unwrap_err(), backup_conflict());
    assert_eq!(fixture.state(), (2, "wal".into()));
    assert_eq!(receipt(&fixture.path), original);
    let changed = receipt(&fixture.backup());
    assert_eq!(changed.len(), original.len());
    assert_ne!(changed, original);
    assert_eq!(fixture.migrate(&files).unwrap_err(), backup_conflict());
    assert_eq!(files.published.get(), 1);
    assert_eq!(receipt(&fixture.backup()), changed);
    assert_eq!(receipt(&fixture.path), original);
}

#[test]
fn stale_backup_space_and_wrong_owner_do_not_advance_or_replace_evidence() {
    let fixture = Fixture::new("blocked");
    fixture.seed(2);
    let bytes = fs::read(&fixture.path).unwrap();
    let tiny = LocalFiles {
        bytes: 4096,
        ..LocalFiles::unlimited()
    };
    assert_eq!(fixture.migrate(&tiny).unwrap_err(), insufficient_space());
    assert!(!fixture.backup().exists());
    assert_eq!(fs::read(&fixture.path).unwrap(), bytes);
    let db = Connection::open(&fixture.path).unwrap();
    db.execute("UPDATE owner SET person='different'", [])
        .unwrap();
    assert_eq!(
        fixture.migrate(&tiny).unwrap_err().code,
        "notebook.store_owner_mismatch"
    );
    db.execute(
        "UPDATE owner SET person=?1",
        [&fixture.scope.owner_person_id],
    )
    .unwrap();
    drop(db);

    let files = LocalFiles::unlimited();
    let stopped = fixture.store.inspect_guarded(
        &fixture.scope,
        &files,
        || Ok(()),
        || Err::<(), _>(unavailable()),
    );
    assert!(stopped.is_err());
    let backup = fs::read(fixture.backup()).unwrap();
    let db = Connection::open(&fixture.path).unwrap();
    db.execute(
        "UPDATE operations SET fingerprint='changed-by-legacy-writer'",
        [],
    )
    .unwrap();
    drop(db);
    assert_eq!(fixture.migrate(&files).unwrap_err(), backup_conflict());
    assert_eq!(fixture.state().0, 2);
    assert_eq!(files.published.get(), 1);
    assert_eq!(fs::read(fixture.backup()).unwrap(), backup);
}

#[test]
fn legacy_writer_reservation_and_old_connections_are_fenced() {
    let fixture = Fixture::new("old-clients");
    fixture.seed(2);
    let mut writer = Connection::open(&fixture.path).unwrap();
    let tx = writer
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let files = LocalFiles::unlimited();
    assert_eq!(
        fixture.migrate(&files).unwrap_err().code,
        "notebook.migration_busy"
    );
    assert!(!fixture.backup().exists());
    tx.commit().unwrap();

    let mut reader = Connection::open(&fixture.path).unwrap();
    let old = reader.transaction().unwrap();
    assert_eq!(
        existing_store_version(&old, &fixture.scope).unwrap(),
        Some(2)
    );
    let stale = Connection::open(&fixture.path).unwrap();
    assert_eq!(
        existing_store_version(&stale, &fixture.scope).unwrap(),
        Some(2)
    );
    // A committed row is still only in WAL because the old reader pins its earlier snapshot.
    stale
        .execute(
            "UPDATE templates SET revision=3 WHERE id='old-template'",
            [],
        )
        .unwrap();
    assert!(
        fs::metadata(fixture.path.with_file_name("notebook.sqlite3-wal"))
            .unwrap()
            .len()
            > 32
    );
    fixture.migrate(&files).unwrap();
    assert_eq!(
        existing_store_version(&old, &fixture.scope).unwrap(),
        Some(2)
    );
    assert!(old.execute("UPDATE templates SET revision=99", []).is_err());
    drop(old);
    assert!(
        stale
            .execute("UPDATE templates SET revision=99", [])
            .is_err()
    );
    assert_eq!(
        fixture.store.templates(&fixture.scope).unwrap()[0].revision,
        3
    );
    let backup = standalone_reader(&fixture.backup(), &fixture.scope, 2).unwrap();
    assert_eq!(
        backup
            .query_row("SELECT revision FROM templates", [], |r| r.get::<_, u64>(0))
            .unwrap(),
        3
    );
}

#[test]
#[ignore = "requires workspace-managed fixtures and a child process"]
fn migration_crash_reopens_original_v1_then_resumes_from_the_same_copy() {
    if let Some(path) = std::env::var_os(CHILD_ROOT) {
        let root = PathBuf::from(path).canonicalize().unwrap();
        let scratch = managed_scratch();
        assert!(root != scratch && root.starts_with(scratch));
        let child = Fixture::at(root);
        let commit = std::env::var_os(CHILD_COMMIT).is_some();
        child
            .store
            .inspect_guarded(
                &child.scope,
                &LocalFiles::unlimited(),
                || Ok(()),
                || {
                    if !commit {
                        std::process::exit(81);
                    }
                    Ok(())
                },
            )
            .unwrap();
        std::process::exit(82);
    }
    let fixture = Fixture::new("process-exit-v1");
    let (_, legacy) = fixture.seed(1);
    assert_eq!(fixture.state(), (1, "delete".into()));
    let run = |commit| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--ignored", "--exact", "migration::tests::migration_crash_reopens_original_v1_then_resumes_from_the_same_copy"])
            .env(CHILD_ROOT, &fixture.root);
        if commit {
            command.env(CHILD_COMMIT, "1");
        } else {
            command.env_remove(CHILD_COMMIT);
        }
        let output = command.output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(if commit { 82 } else { 81 }),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(false);
    assert_eq!(fixture.state(), (1, "wal".into()));
    let snapshot = fs::read(fixture.backup()).unwrap();
    run(true);
    assert_eq!(fixture.state(), (3, "wal".into()));
    assert_eq!(fs::read(fixture.backup()).unwrap(), snapshot);
    assert_eq!(
        fixture
            .store
            .operation(&fixture.scope, "recorded-key")
            .unwrap()
            .unwrap(),
        parse(&legacy).unwrap()
    );
}
