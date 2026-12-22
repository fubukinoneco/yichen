use std::{
    fs,
    path::PathBuf,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use yichen_contracts::{NotebookCommitRequest, NotebookScopeToken};
use yichen_notebook::{NotebookScope, NotebookStore};

const MIB: usize = 1024 * 1024;
const EDITS: u64 = 100;

#[test]
#[ignore = "isolated managed scale diagnostic: two runs of 100 title-only edits"]
fn durable_receipt_growth_for_small_edits_of_large_notes() {
    let scratch = PathBuf::from(
        std::env::var_os("YICHEN_ARTIFACT_OUTPUT")
            .expect("run from the workspace artifact manager"),
    );
    let scratch = scratch.canonicalize().unwrap();
    let work = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    assert!(scratch.starts_with(work.join(".tmp").join("managed-runs")));
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    for mib in [1, 10] {
        let root = scratch.join(format!("notebook-{mib}mib-{}-{nonce}", std::process::id()));
        fs::create_dir(&root).unwrap();
        measure(root, mib);
    }
}

fn measure(root: PathBuf, body_mib: usize) {
    let owner = "a".repeat(64);
    let workspace = "b".repeat(32);
    let token = NotebookScopeToken {
        owner_person_id: owner.clone(),
        workspace_id: workspace.clone(),
        auth_epoch: "fixture-epoch".into(),
    };
    let scope = NotebookScope::new(&owner, &workspace).unwrap();
    let store = NotebookStore::new(root.clone()).unwrap();
    let path = root
        .join(owner)
        .join("modules")
        .join("notebook")
        .join(workspace)
        .join("notebook.sqlite3");
    let mut request = NotebookCommitRequest {
        scope_token: token,
        operation_id: "save-000".into(),
        document_id: "fixture-note".into(),
        expected_revision: None,
        document: json!({"id":"fixture-note","title":"Edit 000","revision":0,"updatedAt":"",
            "page":{},"content":{"header":[],"main":[{"value":"x".repeat(body_mib * MIB)}],"footer":[]},"leaves":[]}),
        draft_id: None,
        draft_generation: None,
    };
    let first_request = request.clone();
    let start = Instant::now();
    let mut initial_main_bytes = 0;
    // Initial save plus 100 edits, each changing just the title and required revision metadata.
    for edit in 0..=EDITS {
        request.operation_id = format!("save-{edit:03}");
        request.expected_revision = (edit != 0).then_some(edit);
        request.document["title"] = json!(format!("Edit {edit:03}"));
        request.document["revision"] = json!(edit);
        let result = store
            .commit(&scope, request.clone(), 1_700_000_000_000 + edit)
            .unwrap();
        assert_eq!(result.receipt.revision, edit + 1);
        if matches!(edit, 0 | 10 | EDITS) {
            let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let (rows, manifest_bytes, chunk_bytes): (u64, u64, u64) = db.query_row(
                "SELECT count(*),sum(length(CAST(result AS BLOB))), (SELECT sum(length(bytes)) FROM receipt_chunks) FROM operations_v3",
                [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).unwrap();
            let pages: u64 = db.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
            let page_size: u64 = db.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap();
            assert_eq!(rows, edit + 1);
            let main_bytes = fs::metadata(&path).unwrap().len();
            if edit == 0 {
                initial_main_bytes = main_bytes;
            }
            let body_bytes = (body_mib * MIB) as u64;
            assert!(manifest_bytes + chunk_bytes < body_bytes + 8 * MIB as u64);
            assert!(main_bytes < initial_main_bytes + 20 * MIB as u64);
            eprintln!(
                "body_mib={body_mib} edits={edit} receipt_rows={rows} manifest_bytes={manifest_bytes} chunk_bytes={chunk_bytes} db_page_bytes={} db_main_bytes={main_bytes} elapsed_ms={}",
                pages * page_size,
                start.elapsed().as_millis()
            );
        }
    }
    drop(store);
    let reopened = NotebookStore::new(root).unwrap();
    let start = Instant::now();
    let first = reopened.operation(&scope, "save-000").unwrap().unwrap();
    let first_ms = start.elapsed().as_millis();
    let start = Instant::now();
    let last = reopened.operation(&scope, "save-100").unwrap().unwrap();
    let last_ms = start.elapsed().as_millis();
    assert_eq!(first["document"]["title"], "Edit 000");
    assert_eq!(first["receipt"]["revision"], 1);
    assert_eq!(last["document"]["title"], "Edit 100");
    assert_eq!(last["receipt"]["revision"], 101);
    let replay = reopened
        .commit(&scope, first_request.clone(), 1_800_000_000_000)
        .unwrap();
    assert_eq!(serde_json::to_value(replay).unwrap(), first);
    let mut conflicting = first_request;
    conflicting.document["title"] = json!("not the original request");
    assert_eq!(
        reopened
            .commit(&scope, conflicting, 1_800_000_000_000)
            .unwrap_err()
            .code,
        "notebook.operation_mismatch"
    );
    assert_eq!(
        reopened.get(&scope, "fixture-note").unwrap().unwrap(),
        last["document"]
    );
    eprintln!(
        "body_mib={body_mib} reopened_first_receipt_ms={first_ms} reopened_last_receipt_ms={last_ms} exact_replay_ok=true"
    );
}
