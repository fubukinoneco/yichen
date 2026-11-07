use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::ipc::fresh_trace;
use yichen_contracts::CommandOutcome;

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn fixture() -> (PathBuf, DesktopAnnotationStoreState) {
    let root = std::env::temp_dir().join(format!(
        "yichen-annotation-local-object-{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let store = DesktopAnnotationStoreState::new(root.clone()).unwrap();
    (root, store)
}

fn object(digit: char) -> NativeMemberComponentProjectionObject {
    NativeMemberComponentProjectionObject::ReaderDocumentSha256 {
        sha256: digit.to_string().repeat(64),
    }
}

fn envelope<T>(command: &str, payload: T) -> CommandEnvelope<T> {
    CommandEnvelope::new(
        fresh_trace().unwrap(),
        format!("local-object-{}", SEQUENCE.fetch_add(1, Ordering::Relaxed)),
        command,
        payload,
    )
    .unwrap()
}

fn succeeded<T>(response: CommandResponseEnvelope<T>) -> T {
    match response.outcome {
        CommandOutcome::Succeeded { data } => data,
        _ => panic!("expected success"),
    }
}

fn mutation(instance: &str, digit: char, revision: u64, id: &str) -> AnnotationMutationRequest {
    AnnotationMutationRequest {
        component_id: "yichen.reader".to_owned(),
        instance_id: instance.to_owned(),
        object: Some(object(digit)),
        mutation_id: id.to_owned(),
        expected_revision: revision,
        record_id: "note-01".to_owned(),
        record_type: "note".to_owned(),
        anchor: serde_json::json!({"version":1,"kind":"section","index":0}),
        body: "saved note".to_owned(),
        member_projection: None,
    }
}

fn list(instance: &str, digit: char) -> AnnotationScopeRequest {
    AnnotationScopeRequest {
        component_id: "yichen.reader".to_owned(),
        instance_id: instance.to_owned(),
        object: Some(object(digit)),
        cursor: None,
        limit: 50,
        include_deleted: false,
        member_projection: None,
    }
}

fn upsert(
    store: &DesktopAnnotationStoreState,
    request: AnnotationMutationRequest,
) -> AnnotationRecord {
    succeeded(
        store
            .handle_upsert(
                envelope(ANNOTATION_UPSERT_COMMAND, request),
                Some("person-01"),
            )
            .unwrap(),
    )
}

fn page(store: &DesktopAnnotationStoreState, request: AnnotationScopeRequest) -> AnnotationPage {
    succeeded(
        store
            .handle_list(
                envelope(ANNOTATION_LIST_COMMAND, request),
                Some("person-01"),
            )
            .unwrap(),
    )
}

#[test]
fn saved_object_reopens_and_replays_from_a_new_instance_without_the_old_instance_file() {
    let (root, store) = fixture();
    let request = mutation("reader-old", 'a', 0, "create-note");
    let created = upsert(&store, request.clone());
    let mut bookmark = mutation("reader-old", 'a', 0, "create-bookmark");
    bookmark.record_id = "bookmark-01".to_owned();
    bookmark.record_type = "bookmark".to_owned();
    bookmark.body.clear();
    let bookmarked = upsert(&store, bookmark);
    let mut instance_only = request.clone();
    instance_only.object = None;
    upsert(&store, instance_only);
    let old_path = store
        .snapshot_path("person-01", "yichen.reader", "reader-old")
        .unwrap();
    fs::remove_file(old_path).unwrap();
    drop(store);

    let store = DesktopAnnotationStoreState::new(root.clone()).unwrap();
    assert_eq!(
        page(&store, list("reader-new", 'a')).records,
        vec![created.clone(), bookmarked]
    );
    let mut replay = request;
    replay.instance_id = "reader-new".to_owned();
    assert_eq!(upsert(&store, replay), created);
    let mut update = mutation("reader-new", 'a', 1, "update-note");
    update.body = "updated after reopening".to_owned();
    let updated = upsert(&store, update);
    assert_eq!(updated.revision, 2);
    let mut deletion = AnnotationDeleteRequest {
        component_id: "yichen.reader".to_owned(),
        instance_id: "reader-new".to_owned(),
        object: Some(object('a')),
        mutation_id: "delete-note".to_owned(),
        expected_revision: 2,
        record_id: "note-01".to_owned(),
        member_projection: None,
    };
    let deleted = succeeded(
        store
            .handle_delete(
                envelope(ANNOTATION_DELETE_COMMAND, deletion.clone()),
                Some("person-01"),
            )
            .unwrap(),
    );
    deletion.instance_id = "reader-third".to_owned();
    assert_eq!(
        succeeded(
            store
                .handle_delete(
                    envelope(ANNOTATION_DELETE_COMMAND, deletion),
                    Some("person-01")
                )
                .unwrap()
        ),
        deleted
    );
    assert_eq!(page(&store, list("reader-third", 'a')).records.len(), 1);
    let scope = LocalAnnotationScope::new("person-01", "yichen.reader", object('a')).unwrap();
    let path = scope.snapshot_path(&root, false).unwrap().unwrap();
    let bytes = fs::read(path).unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["version"], 1);
    assert!(json.get("instance_id").is_none());
    assert!(json["scope"].get("instance_id").is_none());
    let serialized = String::from_utf8(bytes).unwrap();
    for instance in ["reader-old", "reader-new", "reader-third"] {
        assert!(!serialized.contains(instance));
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn object_and_person_namespaces_isolate_record_ids_mutation_replays_and_cas() {
    let (root, store) = fixture();
    let created = upsert(&store, mutation("reader-01", 'a', 0, "same-mutation"));
    assert!(page(&store, list("reader-02", 'b')).records.is_empty());
    let mut other = mutation("reader-02", 'b', 0, "same-mutation");
    other.body = "different document".to_owned();
    let other_created = upsert(&store, other);
    assert_eq!(other_created.revision, 1);
    let mut conflict = mutation("reader-02", 'a', 0, "same-mutation");
    conflict.body = "not the original mutation".to_owned();
    assert_eq!(
        store.handle_upsert(
            envelope(ANNOTATION_UPSERT_COMMAND, conflict),
            Some("person-01")
        ),
        Err("annotation_store.mutation_conflict")
    );
    assert_eq!(
        store.handle_upsert(
            envelope(
                ANNOTATION_UPSERT_COMMAND,
                mutation("reader-02", 'a', 0, "stale-cas")
            ),
            Some("person-01")
        ),
        Err("annotation_store.revision_conflict")
    );
    assert_eq!(page(&store, list("reader-03", 'a')).records, vec![created]);
    assert_eq!(
        page(&store, list("reader-03", 'b')).records,
        vec![other_created]
    );
    assert!(
        succeeded(
            store
                .handle_list(
                    envelope(ANNOTATION_LIST_COMMAND, list("reader-01", 'a')),
                    Some("person-02")
                )
                .unwrap()
        )
        .records
        .is_empty()
    );
    let mut video = list("video-01", 'a');
    video.component_id = "yichen.video_player".to_owned();
    video.object = Some(NativeMemberComponentProjectionObject::VideoContentSha256 {
        sha256: "a".repeat(64),
    });
    assert!(page(&store, video).records.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn object_pages_keep_the_shared_cursor_limits_and_tombstone_contract() {
    let (root, store) = fixture();
    for index in 0..3 {
        let mut request = mutation("reader-01", 'a', 0, &format!("create-{index}"));
        request.record_id = format!("note-{index:02}");
        upsert(&store, request);
    }
    let deletion = AnnotationDeleteRequest {
        component_id: "yichen.reader".to_owned(),
        instance_id: "reader-02".to_owned(),
        object: Some(object('a')),
        mutation_id: "delete-01".to_owned(),
        expected_revision: 1,
        record_id: "note-01".to_owned(),
        member_projection: None,
    };
    store
        .handle_delete(
            envelope(ANNOTATION_DELETE_COMMAND, deletion),
            Some("person-01"),
        )
        .unwrap();
    let mut request = list("reader-03", 'a');
    request.limit = 1;
    let first = page(&store, request.clone());
    assert_eq!(first.records[0].record_id, "note-00");
    request.cursor = first.next_cursor;
    let second = page(&store, request.clone());
    assert_eq!(second.records[0].record_id, "note-02");
    assert!(second.next_cursor.is_none());
    request.cursor = None;
    request.limit = 50;
    request.include_deleted = true;
    assert_eq!(page(&store, request.clone()).records.len(), 3);
    request.limit = 51;
    assert_eq!(
        store
            .handle_list(
                envelope(ANNOTATION_LIST_COMMAND, request),
                Some("person-01")
            )
            .unwrap_err(),
        "annotation_store.page_invalid"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn object_selection_rejects_invalid_content_identity_and_mixed_member_selectors() {
    let (root, store) = fixture();
    let mut invalid = list("reader-01", 'a');
    invalid.object = Some(NativeMemberComponentProjectionObject::VideoContentSha256 {
        sha256: "a".repeat(64),
    });
    assert_eq!(
        store
            .handle_list(
                envelope(ANNOTATION_LIST_COMMAND, invalid),
                Some("person-01")
            )
            .unwrap_err(),
        "annotation_store.object_invalid"
    );
    let mut invalid = mutation("reader-01", 'a', 0, "invalid-sha");
    invalid.object = Some(
        NativeMemberComponentProjectionObject::ReaderDocumentSha256 {
            sha256: "A".repeat(64),
        },
    );
    assert_eq!(
        store.handle_upsert(
            envelope(ANNOTATION_UPSERT_COMMAND, invalid),
            Some("person-01")
        ),
        Err("annotation_store.object_invalid")
    );
    let selector = NativeMemberComponentProjectionSelector {
        workspace_id: "workspace-01".to_owned(),
        member_id: "d".repeat(32),
        object: Some(object('a')),
    };
    let mut mixed_list = list("reader-01", 'a');
    mixed_list.member_projection = Some(selector.clone());
    assert_eq!(
        store
            .handle_list(
                envelope(ANNOTATION_LIST_COMMAND, mixed_list),
                Some("person-01")
            )
            .unwrap_err(),
        "annotation_store.scope_invalid"
    );
    let mut mixed_upsert = mutation("reader-01", 'a', 0, "mixed-selector");
    mixed_upsert.member_projection = Some(selector.clone());
    assert_eq!(
        store.handle_upsert(
            envelope(ANNOTATION_UPSERT_COMMAND, mixed_upsert),
            Some("person-01")
        ),
        Err("annotation_store.scope_invalid")
    );
    let mixed_delete = AnnotationDeleteRequest {
        component_id: "yichen.reader".to_owned(),
        instance_id: "reader-01".to_owned(),
        object: Some(object('a')),
        mutation_id: "mixed-delete".to_owned(),
        expected_revision: 1,
        record_id: "note-01".to_owned(),
        member_projection: Some(selector),
    };
    assert_eq!(
        store.handle_delete(
            envelope(ANNOTATION_DELETE_COMMAND, mixed_delete),
            Some("person-01")
        ),
        Err("annotation_store.scope_invalid")
    );
    assert!(!root.join("person-01").exists());
    let mut value = serde_json::to_value(mutation("reader-01", 'a', 0, "unknown-owner")).unwrap();
    value["object"]["person_id"] = serde_json::json!("person-02");
    assert!(serde_json::from_value::<AnnotationMutationRequest>(value).is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn object_snapshot_keeps_bounded_backup_recovery_and_scope_validation() {
    let (root, store) = fixture();
    let created = upsert(&store, mutation("reader-01", 'a', 0, "create"));
    let mut update = mutation("reader-02", 'a', 1, "update");
    update.body = "second version".to_owned();
    upsert(&store, update);
    let scope = LocalAnnotationScope::new("person-01", "yichen.reader", object('a')).unwrap();
    let path = scope.snapshot_path(&root, false).unwrap().unwrap();
    fs::write(&path, b"{broken").unwrap();
    assert_eq!(page(&store, list("reader-03", 'a')).records, vec![created]);
    let recovered = upsert(&store, mutation("reader-03", 'a', 1, "recover"));
    assert_eq!(recovered.revision, 2);
    assert!(path.with_extension("json.corrupt").is_file());
    let other = LocalAnnotationScope::new("person-01", "yichen.reader", object('b')).unwrap();
    let other_path = other.snapshot_path(&root, true).unwrap().unwrap();
    fs::copy(&path, &other_path).unwrap();
    assert_eq!(
        store
            .handle_list(
                envelope(ANNOTATION_LIST_COMMAND, list("reader-04", 'b')),
                Some("person-01")
            )
            .unwrap_err(),
        "annotation_store.state_invalid"
    );
    fs::write(&other_path, vec![b'x'; MAX_STORE_BYTES + 1]).unwrap();
    assert_eq!(
        store
            .handle_list(
                envelope(ANNOTATION_LIST_COMMAND, list("reader-04", 'b')),
                Some("person-01")
            )
            .unwrap_err(),
        "annotation_store.state_invalid"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn unsafe_object_sidecars_and_directories_fail_without_modifying_saved_records() {
    let (root, store) = fixture();
    let created = upsert(&store, mutation("reader-01", 'a', 0, "create"));
    let scope = LocalAnnotationScope::new("person-01", "yichen.reader", object('a')).unwrap();
    let path = scope.snapshot_path(&root, false).unwrap().unwrap();
    let before = fs::read(&path).unwrap();
    for extension in ["json.next", "json.backup", "json.corrupt"] {
        let sidecar = path.with_extension(extension);
        fs::create_dir(&sidecar).unwrap();
        assert_eq!(
            store.handle_upsert(
                envelope(
                    ANNOTATION_UPSERT_COMMAND,
                    mutation("reader-02", 'a', 1, "unsafe")
                ),
                Some("person-01")
            ),
            Err("annotation_store.path_invalid")
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_dir(sidecar).unwrap();
    }
    assert_eq!(page(&store, list("reader-03", 'a')).records, vec![created]);
    let blocked = root.join("person-02");
    fs::write(&blocked, b"not a directory").unwrap();
    assert_eq!(
        store
            .handle_list(
                envelope(ANNOTATION_LIST_COMMAND, list("reader-03", 'a')),
                Some("person-02")
            )
            .unwrap_err(),
        "annotation_store.path_invalid"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn concurrent_instances_share_one_object_writer_and_cas_revision() {
    let (root, store) = fixture();
    upsert(&store, mutation("reader-01", 'a', 0, "create"));
    let store = Arc::new(store);
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let workers: Vec<_> = ["reader-02", "reader-03"]
        .into_iter()
        .map(|instance| {
            let store = Arc::clone(&store);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let mut request = mutation(instance, 'a', 1, instance);
                request.body = instance.to_owned();
                barrier.wait();
                store.handle_upsert(
                    envelope(ANNOTATION_UPSERT_COMMAND, request),
                    Some("person-01"),
                )
            })
        })
        .collect();
    let outcomes: Vec<_> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 1);
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| matches!(outcome, Err("annotation_store.revision_conflict")))
            .count(),
        1
    );
    assert_eq!(page(&store, list("reader-04", 'a')).records[0].revision, 2);
    fs::remove_dir_all(root).unwrap();
}
