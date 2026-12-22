use std::process::Command;
use std::sync::{Arc, Barrier};
use std::time::Instant;

use super::*;
use crate::migration::tests::{fixture_root, managed_scratch};

const MIB: usize = 1024 * 1024;
const TIME: &str = "2026-12-20T06:00:00.000Z";
const CRASH_DIR: &str = "YICHEN_NOTEBOOK_SAVE_CHILD_ROOT";
const CRASH_PHASE: &str = "YICHEN_NOTEBOOK_SAVE_CHILD_COMMIT";

fn scope() -> NotebookScope {
    NotebookScope::new("a".repeat(64), "b".repeat(32)).unwrap()
}

fn request(id: &str, expected: Option<u64>, body: &str) -> NotebookCommitRequest {
    let scope = scope();
    NotebookCommitRequest {
        scope_token: NotebookScopeToken {
            owner_person_id: scope.owner_person_id,
            workspace_id: scope.workspace_id,
            auth_epoch: "fixture".into(),
        },
        operation_id: id.into(),
        document_id: "note".into(),
        expected_revision: expected,
        document: json!({"id":"note","title":id,"kind":"paged","revision":expected.unwrap_or(0),"updatedAt":"",
            "page":{},"content":{"header":[],"main":[{"value":body,"unknown":{"exact":true}}],"footer":[]},"leaves":[]}),
        draft_id: None,
        draft_generation: None,
    }
}

fn random_text(len: usize, mut state: u64) -> String {
    const TABLE: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_";
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            char::from(TABLE[(state & 63) as usize])
        })
        .collect()
}

fn result(request: &NotebookCommitRequest, revision: u64) -> NotebookCommitResult {
    let mut document = request.document.clone();
    document["revision"] = json!(revision);
    document["updatedAt"] = json!(TIME);
    NotebookCommitResult {
        document,
        receipt: NotebookCommitReceipt {
            operation_id: request.operation_id.clone(),
            document_id: request.document_id.clone(),
            revision,
            updated_at: TIME.into(),
        },
    }
}

fn sample_db() -> Connection {
    let mut db = Connection::open_in_memory().unwrap();
    initialize_store(&mut db, &scope()).unwrap();
    db
}

fn transaction(db: &mut Connection) -> Transaction<'_> {
    db.transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap()
}

#[test]
fn shared_chunks_and_duplicate_failure_preserve_exact_receipts() {
    let mut db = sample_db();
    let body = random_text(128 * 1024, 400);
    let first = result(&request("first", None, &body), 1);
    let second = result(&request("second", Some(1), &body), 2);
    let mut tx = transaction(&mut db);
    record(&mut tx, "first", "fp-1", &first).unwrap();
    record(&mut tx, "second", "fp-2", &second).unwrap();
    tx.commit().unwrap();
    let original = serde_json::to_value(first).unwrap();
    assert!(lookup(&db, "never-seen", None).unwrap().is_none());
    assert_eq!(
        lookup(&db, "first", Some("fp-1")).unwrap().unwrap().result,
        original
    );
    assert_eq!(
        lookup(&db, "second", None).unwrap().unwrap().result,
        serde_json::to_value(second).unwrap()
    );
    assert!(
        lookup(&db, "first", Some("not-the-original"))
            .is_err_and(|e| e.code == "notebook.operation_mismatch")
    );
    let chunk_sizes = |db: &Connection| {
        db.query_row(
            "SELECT COUNT(*),SUM(length(bytes)) FROM receipt_chunks",
            [],
            |r| Ok((r.get::<_, u64>(0)?, r.get::<_, u64>(1)?)),
        )
        .unwrap()
    };
    let before = chunk_sizes(&db);
    assert!(before.1 < (body.len() * 2 - MIN_CHUNK) as u64);
    let mut tx = transaction(&mut db);
    let different = result(&request("first", None, &random_text(128 * 1024, 649)), 1);
    assert!(record(&mut tx, "first", "other-fingerprint", &different).is_err());
    tx.commit().unwrap();
    assert_eq!(
        chunk_sizes(&db),
        before,
        "failed duplicate left no unattached chunks"
    );
    assert_eq!(
        lookup(&db, "first", None).unwrap().unwrap().result,
        original
    );
}

#[test]
fn corrupt_receipt_bounds_order_chunks_utf8_and_operation_key_fail_closed() {
    let mut db = sample_db();
    let body = random_text(128 * 1024, 400);
    let original = result(&request("a", None, &body), 1);
    let mut tx = transaction(&mut db);
    record(&mut tx, "a", "fp-a", &original).unwrap();
    tx.commit().unwrap();
    let manifest: Vec<u8> = db
        .query_row("SELECT result FROM operations_v3 WHERE id='a'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let first = &manifest[HEADER_LEN..HEADER_LEN + DIGEST_LEN];
    let second = &manifest[HEADER_LEN + DIGEST_LEN..HEADER_LEN + 2 * DIGEST_LEN];
    assert_ne!(first, second);
    for mutation in [
        "length",
        "oversized",
        "invalid-text",
        "order",
        "missing",
        "wrong-bytes",
        "wrong-key",
    ] {
        let mut tx = transaction(&mut db);
        let sql = "UPDATE operations_v3 SET result=?1 WHERE id='a'";
        match mutation {
            "length" => {
                let mut broken = manifest.clone();
                broken[MANIFEST_TAG.len()..MANIFEST_TAG.len() + 4]
                    .copy_from_slice(&u32::MAX.to_le_bytes());
                tx.execute(sql, [broken]).unwrap();
            }
            "oversized" => {
                tx.execute(
                    "UPDATE operations_v3 SET result=zeroblob(?1)",
                    [(MAX_MANIFEST + 1) as u32],
                )
                .unwrap();
            }
            "invalid-text" => {
                tx.execute("UPDATE operations_v3 SET result=CAST(x'ff' AS TEXT)", [])
                    .unwrap();
            }
            "order" => {
                let mut broken = manifest.clone();
                broken[HEADER_LEN..HEADER_LEN + DIGEST_LEN].copy_from_slice(second);
                broken[HEADER_LEN + DIGEST_LEN..HEADER_LEN + 2 * DIGEST_LEN].copy_from_slice(first);
                tx.execute(sql, [broken]).unwrap();
            }
            "missing" => {
                tx.execute("DELETE FROM receipt_chunks WHERE digest=?1", [first])
                    .unwrap();
            }
            "wrong-bytes" => {
                tx.execute(
                    "UPDATE receipt_chunks SET bytes=zeroblob(length(bytes)) WHERE digest=?1",
                    [first],
                )
                .unwrap();
                let next = result(&request("b", None, &body), 1);
                assert!(
                    record(&mut tx, "b", "fp-b", &next)
                        .is_err_and(|e| e.code == "notebook.store_corrupt")
                );
            }
            "wrong-key" => {
                tx.execute("UPDATE operations_v3 SET id='alien' WHERE id='a'", [])
                    .unwrap();
            }
            _ => unreachable!(),
        }
        assert!(
            lookup(
                &tx,
                if mutation == "wrong-key" {
                    "alien"
                } else {
                    "a"
                },
                None
            )
            .is_err_and(|error| error.code == "notebook.store_corrupt"),
            "{mutation}"
        );
    }
    assert_eq!(
        lookup(&db, "a", None).unwrap().unwrap().result,
        serde_json::to_value(original).unwrap()
    );
}

#[test]
fn raw_legacy_receipt_reassembles_exact_utf8_across_chunk_boundaries() {
    let mut db = sample_db();
    let body = "\u{7238}\u{1d11e}\u{1f602}".repeat(20_000);
    let raw = format!(
        "\n{}  ",
        serde_json::to_string(&result(&request("uni", None, &body), 1)).unwrap()
    );
    assert!(chunks(raw.as_bytes()).any(|chunk| std::str::from_utf8(chunk).is_err()));
    let tx = transaction(&mut db);
    let packed = pack_legacy(&tx, "uni", &raw).unwrap().unwrap();
    assert_eq!(
        decode_raw(&tx, ValueRef::Blob(&packed)).unwrap().as_bytes(),
        raw.as_bytes()
    );
    tx.commit().unwrap();
}

#[test]
fn sqlite_full_cannot_leave_a_partial_chunked_receipt() {
    let mut db = sample_db();
    let first = result(&request("first", None, &random_text(128 * 1024, 400)), 1);
    let mut tx = transaction(&mut db);
    record(&mut tx, "first", "fp-1", &first).unwrap();
    tx.commit().unwrap();
    let before: u32 = db
        .query_row("SELECT count(*) FROM receipt_chunks", [], |r| r.get(0))
        .unwrap();
    let pages: u32 = db.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
    db.pragma_update(None, "max_page_count", pages).unwrap();
    let next = result(&request("second", Some(1), &random_text(MIB, 717)), 2);
    let mut tx = transaction(&mut db);
    assert!(record(&mut tx, "second", "fp-2", &next).is_err());
    drop(tx);
    assert!(lookup(&db, "second", None).unwrap().is_none());
    assert_eq!(
        db.query_row("SELECT count(*) FROM receipt_chunks", [], |r| r
            .get::<_, u32>(0))
            .unwrap(),
        before
    );
    assert_eq!(
        lookup(&db, "first", None).unwrap().unwrap().result,
        serde_json::to_value(first).unwrap()
    );
}

fn seed(label: &str) -> (PathBuf, NotebookStore, NotebookCommitRequest) {
    let root = fixture_root(label);
    let store = NotebookStore::new(root.clone()).unwrap();
    store
        .commit(&scope(), request("first", None, "committed"), 1)
        .unwrap();
    let mut edit = request("next", Some(1), &random_text(MIB, 717));
    store
        .checkpoint_guarded(
            &scope(),
            NotebookCheckpointPutRequest {
                scope_token: edit.scope_token.clone(),
                instance_id: "instance".into(),
                draft_id: "pending".into(),
                document_id: edit.document_id.clone(),
                expected_checkpoint_revision: None,
                base_revision: Some(1),
                generation: 2,
                document: edit.document.clone(),
                recovery_intent: None,
            },
            || Ok(()),
        )
        .unwrap();
    edit.draft_id = Some("pending".into());
    edit.draft_generation = Some(2);
    (root, store, edit)
}

fn counts(store: &NotebookStore) -> (u64, u64, u64, u64) {
    store
        .open(&scope())
        .unwrap()
        .query_row(
            "SELECT (SELECT count(*) FROM operations_v3),(SELECT count(*) FROM receipt_chunks),
        (SELECT count(*) FROM checkpoints_v3),(SELECT revision FROM documents_v3 WHERE id='note')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap()
}

#[test]
fn production_admission_and_concurrent_cas_keep_the_latest_draft_and_receipt_atomic() {
    let (_, store, edit) = seed("save-atomic");
    let before = counts(&store);
    let denied = store.commit_guarded(&scope(), edit.clone(), 2, || {
        Err::<(), _>(NotebookError::new("test.revoked"))
    });
    assert_eq!(denied.unwrap_err().code, "test.revoked");
    assert_eq!(counts(&store), before);
    assert_eq!(
        store.checkpoints(&scope(), "instance").unwrap()[0].document,
        edit.document
    );
    let barrier = Arc::new(Barrier::new(3));
    let jobs: Vec<_> = ["next", "other"]
        .into_iter()
        .map(|id| {
            let barrier = barrier.clone();
            let store = store.clone();
            let mut edit = edit.clone();
            edit.operation_id = id.into();
            std::thread::spawn(move || {
                barrier.wait();
                store
                    .commit(&scope(), edit.clone(), 2)
                    .map(|result| (edit, result))
            })
        })
        .collect();
    barrier.wait();
    let results: Vec<_> = jobs.into_iter().map(|job| job.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert!(results.iter().any(|result| {
        result
            .as_ref()
            .is_err_and(|error| error.code == "notebook.revision_conflict")
    }));
    let (winner, written) = results.into_iter().find_map(|result| result.ok()).unwrap();
    assert_eq!(
        serde_json::to_value(store.commit(&scope(), winner, 9).unwrap()).unwrap(),
        serde_json::to_value(written).unwrap()
    );
    let (operations, chunks, drafts, revision) = counts(&store);
    assert_eq!((operations, drafts, revision), (2, 0, 2));
    assert!(chunks > 0);
}

#[test]
#[ignore = "requires workspace-managed fixtures and a child process"]
fn abrupt_exit_before_and_after_a_production_save_reopens_atomically() {
    let edit = || {
        let mut edit = request("next", Some(1), &random_text(MIB, 717));
        edit.draft_id = Some("pending".into());
        edit.draft_generation = Some(2);
        edit
    };
    if let Some(path) = std::env::var_os(CRASH_DIR) {
        let path = PathBuf::from(path).canonicalize().unwrap();
        let scratch = managed_scratch();
        assert!(path != scratch && path.starts_with(scratch));
        let store = NotebookStore::new(path).unwrap();
        let commit = std::env::var_os(CRASH_PHASE).is_some();
        store
            .commit_guarded(&scope(), edit(), 2, || {
                if !commit {
                    std::process::exit(72);
                }
                Ok(())
            })
            .unwrap();
        std::process::exit(73);
    }
    let (root, store, _) = seed("save-process-exit");
    let before = counts(&store);
    for (commit, code) in [(false, 72), (true, 73)] {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--ignored", "--exact", "receipt_storage::tests::abrupt_exit_before_and_after_a_production_save_reopens_atomically"])
            .env(CRASH_DIR, &root);
        if commit {
            command.env(CRASH_PHASE, "1");
        } else {
            command.env_remove(CRASH_PHASE);
        }
        let output = command.output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if commit {
            let recorded = store.operation(&scope(), "next").unwrap().unwrap();
            assert_eq!(recorded["document"]["content"], edit().document["content"]);
            let (operations, chunks, drafts, revision) = counts(&store);
            assert_eq!((operations, drafts, revision), (2, 0, 2));
            assert!(chunks > 0);
        } else {
            assert!(store.operation(&scope(), "next").unwrap().is_none());
            assert_eq!(counts(&store), before);
        }
    }
}

#[test]
#[ignore = "managed scale diagnostic: 100 mixed edits of a 10 MiB random note"]
fn ten_mib_mixed_history_stays_near_changed_chunk_size() {
    let store = NotebookStore::new(
        managed_scratch().join(fixture_root("mixed-growth").file_name().unwrap()),
    )
    .unwrap();
    let path = store.workspace_directory(&scope()).join(DATABASE_NAME);
    let mut body = random_text(10 * MIB, 772339);
    let mut alternate = None;
    let mut pins = Vec::new();
    let mut baseline = 0;
    let start = Instant::now();
    for edit in 0..=100_u64 {
        match edit {
            21..=40 => body.insert_str(body.len() / 2, &format!("_{edit}_insert_")),
            41..=60 => {
                body.insert_str(0, &format!("head-{edit}"));
                body.push_str(&format!("tail-{edit}"));
            }
            61..=80 => {
                let alternate =
                    alternate.get_or_insert_with(|| format!("undo-head-{body}-redo-tail"));
                std::mem::swap(&mut body, alternate);
            }
            81..=100 => {
                let offset = (edit as usize * 461_127 + 239) % (body.len() - 63);
                body.replace_range(offset..offset + 59, &random_text(59, edit * 11_009));
            }
            _ => {}
        }
        let id = format!("edit-{edit:03}");
        let saved = store
            .commit(
                &scope(),
                request(&id, (edit > 0).then_some(edit), &body),
                1 + edit,
            )
            .unwrap();
        assert_eq!(saved.receipt.revision, edit + 1);
        if edit % 20 == 0 || edit == 1 {
            let digest =
                Sha256::digest(serde_json::to_vec(&serde_json::to_value(saved).unwrap()).unwrap());
            pins.push((id, digest));
        }
        if edit % 20 == 0 {
            let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let (ops, manifest, chunks, bytes): (u64, u64, u64, u64) = db.query_row(
                "SELECT (SELECT count(*) FROM operations_v3),(SELECT sum(length(result)) FROM operations_v3),
                 (SELECT count(*) FROM receipt_chunks),(SELECT sum(length(bytes)) FROM receipt_chunks)",
                [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            ).unwrap();
            let cold = fs::metadata(&path).unwrap().len();
            eprintln!(
                "mixed edits={edit} rows={ops} manifest_bytes={manifest} chunk_rows={chunks} chunk_bytes={bytes} main_bytes={cold} elapsed_ms={}",
                start.elapsed().as_millis()
            );
            if edit == 0 {
                baseline = cold;
            }
            assert_eq!(ops, edit + 1);
            assert!(cold < baseline + 32 * MIB as u64);
        }
    }
    for (id, digest) in pins {
        let start = Instant::now();
        let raw = store.operation(&scope(), &id).unwrap().unwrap();
        assert_eq!(Sha256::digest(serde_json::to_vec(&raw).unwrap()), digest);
        eprintln!(
            "mixed receipt={id} exact=true decode_ms={}",
            start.elapsed().as_millis()
        );
    }
}
