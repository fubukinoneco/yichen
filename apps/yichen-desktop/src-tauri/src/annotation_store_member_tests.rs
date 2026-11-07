use super::*;
use crate::component_member_data_scope::{MemberAnnotationObject, MemberComponentDataScope};
use std::sync::atomic::{AtomicU64, Ordering};
use yichen_components::NetworkComponentInstanceOwner;

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(1);

fn fixture() -> (PathBuf, DesktopAnnotationStoreState, String) {
    let root = std::env::temp_dir().join(format!(
        "yichen-member-annotation-store-{}-{}",
        std::process::id(),
        NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
    ));
    let host = "a".repeat(64);
    fs::create_dir_all(root.join(&host)).unwrap();
    let store = DesktopAnnotationStoreState::new(root.clone()).unwrap();
    (root, store, host)
}

fn scope(
    host: &str,
    member: char,
    device: &str,
    workspace: &str,
    document: char,
) -> MemberAnnotationScope {
    let component = MemberComponentDataScope::from_network_owner(
        host,
        &NetworkComponentInstanceOwner {
            workspace_id: workspace.to_owned(),
            person_id: "b".repeat(64),
            device_id: device.to_owned(),
            member_id: Some(member.to_string().repeat(32)),
            client_session_id: "c".repeat(32),
            component_id: "yichen.reader".to_owned(),
        },
    )
    .unwrap();
    MemberAnnotationScope::new(
        component,
        MemberAnnotationObject::ReaderDocumentSha256 {
            sha256: document.to_string().repeat(64),
        },
    )
    .unwrap()
}

fn upsert(mutation: &str, expected_revision: u64, body: &str) -> MemberAnnotationUpsertInput {
    MemberAnnotationUpsertInput {
        mutation_id: mutation.to_owned(),
        expected_revision,
        record_id: "note-1".to_owned(),
        record_type: "note".to_owned(),
        anchor: serde_json::json!({"version":1,"kind":"section","index":0}),
        body: body.to_owned(),
    }
}

fn list() -> MemberAnnotationListInput {
    MemberAnnotationListInput {
        cursor: None,
        limit: 50,
        include_deleted: false,
    }
}

#[test]
fn existing_v1_annotations_keep_their_snapshot_path_cas_and_replay_after_reopening() {
    let (root, store, host) = fixture();
    let member = scope(&host, 'd', "device-1", "workspace-1", '1');
    let legacy = root.join(&host).join("component-member-projections-v1")
        .join(hex::encode(b"workspace-1"))
        .join(hex::encode("d".repeat(32).as_bytes()))
        .join("yichen.reader").join("annotations").join("reader-document-sha256");
    fs::create_dir_all(&legacy).unwrap();
    let target = legacy.join(format!("{}.v1.json", "1".repeat(64)));
    let saved = AnnotationRecord {
        record_id: "note-1".to_owned(), record_type: "note".to_owned(),
        anchor: serde_json::json!({"version":1,"kind":"section","index":0}),
        body: "legacy note".to_owned(), created_at_unix_ms: 1, updated_at_unix_ms: 1,
        revision: 1, deleted_at_unix_ms: None,
    };
    fs::write(&target, serde_json::to_vec(&MemberAnnotationSnapshot {
        version: STORE_VERSION, scope: member.clone(), records: vec![saved.clone()], mutations: Vec::new(),
    }).unwrap()).unwrap();
    assert_eq!(store.member_list(&member, &list()).unwrap().records, vec![saved]);
    let change = upsert("update-legacy", 1, "updated legacy note");
    let updated = store.member_upsert(&member, &change).unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(member.snapshot_path(&root, false).unwrap(), Some(target.canonicalize().unwrap()));
    assert!(target.with_extension("json.backup").exists());
    drop(store);
    let reopened = DesktopAnnotationStoreState::new(root.clone()).unwrap();
    assert_eq!(reopened.member_list(&member, &list()).unwrap().records, vec![updated.clone()]);
    assert_eq!(reopened.member_upsert(&member, &change).unwrap(), updated);
    assert_eq!(reopened.member_upsert(&member, &upsert("stale-legacy", 1, "stale")), Err("annotation_store.revision_conflict"));
    assert!(!root.join(&host).join("m2").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn same_member_new_devices_and_instances_share_stable_object_cas_and_original_mutation_receipts() {
    let (root, store, host) = fixture();
    let first = scope(&host, 'd', "device-1", "workspace-1", '1');
    let second = scope(&host, 'd', "device-2", "workspace-1", '1');
    let create = upsert("mutation-create", 0, "first");
    let created = store.member_upsert(&first, &create).unwrap();
    assert_eq!(created.revision, 1);
    assert_eq!(store.member_upsert(&second, &create).unwrap(), created);
    let update = upsert("mutation-update", 1, "second");
    let updated = store.member_upsert(&second, &update).unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(
        store.member_upsert(&first, &upsert("mutation-stale", 1, "lost update")),
        Err("annotation_store.revision_conflict")
    );
    assert_eq!(
        store.member_upsert(&first, &upsert("mutation-update", 1, "changed payload")),
        Err("annotation_store.mutation_conflict")
    );
    assert_eq!(
        store.member_list(&first, &list()).unwrap().records,
        vec![updated.clone()]
    );
    drop(store);
    let reopened = DesktopAnnotationStoreState::new(root.clone()).unwrap();
    assert_eq!(reopened.member_upsert(&second, &create).unwrap(), created);
    assert_eq!(
        reopened.member_list(&first, &list()).unwrap().records,
        vec![updated]
    );
    let delete = MemberAnnotationDeleteInput {
        mutation_id: "mutation-delete".to_owned(),
        expected_revision: 2,
        record_id: "note-1".to_owned(),
    };
    let deleted = reopened.member_delete(&second, &delete).unwrap();
    assert_eq!(deleted.revision, 3);
    assert_eq!(reopened.member_delete(&first, &delete).unwrap(), deleted);
    assert!(
        reopened
            .member_list(&first, &list())
            .unwrap()
            .records
            .is_empty()
    );
    let bytes = fs::read(first.snapshot_path(&root, false).unwrap().unwrap()).unwrap();
    let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(snapshot["scope"]["component"]["host_person_id"], host);
    assert_eq!(snapshot["scope"]["component"]["member_id"], "d".repeat(32));
    assert!(snapshot.get("person_id").is_none());
    assert!(snapshot.get("instance_id").is_none());
    assert!(
        snapshot["mutations"][0]["fingerprint"]
            .as_str()
            .unwrap()
            .contains("mutation-create")
    );
    assert!(
        !snapshot["mutations"][0]["fingerprint"]
            .as_str()
            .unwrap()
            .contains("instance_id")
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn members_workspaces_and_documents_cannot_fall_back_to_another_saved_annotation_scope() {
    let (root, store, host) = fixture();
    let first = scope(&host, 'd', "device-1", "workspace-1", '1');
    store
        .member_upsert(&first, &upsert("mutation-create", 0, "private member note"))
        .unwrap();
    for other in [
        scope(&host, 'e', "device-1", "workspace-1", '1'),
        scope(&host, 'd', "device-1", "workspace-2", '1'),
        scope(&host, 'd', "device-1", "workspace-1", '2'),
    ] {
        assert!(
            store
                .member_list(&other, &list())
                .unwrap()
                .records
                .is_empty()
        );
    }
    let host_snapshot = AnnotationSnapshot {
        version: STORE_VERSION,
        person_id: host.clone(),
        component_id: "yichen.reader".to_owned(),
        instance_id: "local-reader-instance".to_owned(),
        records: Vec::new(),
        mutations: Vec::new(),
    };
    store.save(host_snapshot).unwrap();
    let host_path = store
        .snapshot_path(&host, "yichen.reader", "local-reader-instance")
        .unwrap();
    let host_bytes = fs::read(&host_path).unwrap();
    store
        .member_upsert(&first, &upsert("mutation-update", 1, "changed member note"))
        .unwrap();
    assert_eq!(fs::read(host_path).unwrap(), host_bytes);
    let other = scope(&host, 'e', "device-1", "workspace-1", '1');
    let source = first.snapshot_path(&root, false).unwrap().unwrap();
    let target = other.snapshot_path(&root, true).unwrap().unwrap();
    fs::copy(source, target).unwrap();
    assert_eq!(
        store.member_list(&other, &list()).unwrap_err(),
        "annotation_store.state_invalid"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn member_annotation_contention_and_unsafe_sidecars_fail_without_changing_the_saved_record() {
    let (root, store, host) = fixture();
    let member = scope(&host, 'd', "device-1", "workspace-1", '1');
    let created = store
        .member_upsert(&member, &upsert("mutation-create", 0, "saved"))
        .unwrap();
    let guard = store.write_lock.lock().unwrap();
    assert_eq!(
        store.member_upsert(&member, &upsert("mutation-busy", 1, "busy")),
        Err("annotation_store.busy")
    );
    drop(guard);
    let path = member.snapshot_path(&root, false).unwrap().unwrap();
    let next = path.with_extension("json.next");
    fs::create_dir(&next).unwrap();
    assert_eq!(
        store.member_upsert(&member, &upsert("mutation-unsafe", 1, "unsafe")),
        Err("component.member_data_path_unsafe")
    );
    fs::remove_dir(next).unwrap();
    assert_eq!(
        store.member_list(&member, &list()).unwrap().records,
        vec![created]
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn member_snapshot_uses_the_original_bounded_backup_recovery_and_commit_strategy() {
    let (root, store, host) = fixture();
    let member = scope(&host, 'd', "device-1", "workspace-1", '1');
    let created = store
        .member_upsert(&member, &upsert("mutation-create", 0, "first"))
        .unwrap();
    store
        .member_upsert(&member, &upsert("mutation-update", 1, "second"))
        .unwrap();
    let path = member.snapshot_path(&root, false).unwrap().unwrap();
    fs::write(&path, b"{corrupt").unwrap();
    assert_eq!(
        store.member_list(&member, &list()).unwrap().records,
        vec![created]
    );
    let recovered = store
        .member_upsert(&member, &upsert("mutation-recover", 1, "recovered"))
        .unwrap();
    assert_eq!(recovered.revision, 2);
    assert_eq!(
        store.member_list(&member, &list()).unwrap().records,
        vec![recovered]
    );
    assert!(path.with_extension("json.corrupt").exists());
    fs::remove_dir_all(root).unwrap();
}
