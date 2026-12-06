use super::*;

#[test]
fn same_member_receipt_replays_once_and_changed_payload_or_native_guard_has_zero_new_effect() {
    let mut fixture = Fixture::new();
    fixture.initialize();
    let actor = fixture.member.clone();
    let mut own = fixture.own_map();
    own["name"] = json!("Committed member design");
    let request = part(&encoded_patch(&own), &own, 1, 10, 20);
    let first = fixture.invoke(&actor, SharedRoomCall::MapPart(request.clone())).unwrap();
    assert_eq!(first.1, Some(IdempotencyResultOrigin::Executed));
    assert_eq!(first.0["progress"]["revision"], 2);
    assert_eq!(fixture.invoke(&actor, SharedRoomCall::MapPart(request.clone())).unwrap(), (first.0.clone(), Some(IdempotencyResultOrigin::Reused)));
    let mut altered = request.clone();
    altered.fragment.push(' ');
    altered.total_byte_length += 1;
    assert_eq!(fixture.invoke(&actor, SharedRoomCall::MapPart(altered)).err(), Some("remote.idempotency_conflict"));
    assert_eq!(fixture.world()["revision"], 2);
    own["name"] = json!("Must not be committed");
    let rejected = part(&encoded_patch(&own), &own, 2, 11, 21);
    assert_eq!(store::invoke(&mut fixture.connection, &fixture.source, &actor, SharedRoomCall::MapPart(rejected), NOW,
        || Err::<(), _>("identity.scope_changed")).err(), Some("identity.scope_changed"));
    assert_eq!(fixture.world()["revision"], 2);
    assert_eq!(fixture.connection.query_row::<i64,_,_>("SELECT count(*) FROM replays", [], |row| row.get(0)).unwrap(), 1);
    assert_eq!(fixture.connection.query_row::<i64,_,_>("SELECT count(*) FROM world_uploads", [], |row| row.get(0)).unwrap(), 0);
}

#[test]
fn guarded_public_write_rechecks_exact_source_at_commit_and_rolls_back_parts_and_receipts() {
    let mut fixture = Fixture::new();
    let initialized = fixture.initialize();
    let actor = fixture.member.clone();
    let original = fixture.world();
    let mut public = map(&original, initialized["public_map_id"].as_str().unwrap()).clone();
    public["name"] = json!("Original public intent");
    let binding = yichen_contracts::ServerPixelRoomMapWriteBinding { schema_version: 1, source_epoch: "host-epoch".into(),
        published_workspace_id: actor.owner.workspace_id().into(), member_id: actor.owner.member_id().into(),
        published_source: yichen_contracts::ServerPixelRoomPublishedSource { owner_person_id: fixture.source.owner_id.clone(),
            personal_workspace_id: fixture.source.workspace_id.clone(), owner_member_id: "9".repeat(32), framework_actor_id: None } };
    let mut request = part(&encoded_patch(&public), &public, 1, 70, 80);
    request.expected_binding = Some(binding.clone());
    for (path, replacement) in [("/source_epoch", json!("new-host-epoch")), ("/member_id", json!("e".repeat(32))),
        ("/published_workspace_id", json!("f".repeat(32))), ("/published_source/owner_person_id", json!("1".repeat(64))),
        ("/published_source/personal_workspace_id", json!("2".repeat(32))),
        ("/published_source/owner_member_id", json!("3".repeat(32))), ("/published_source/framework_actor_id", json!("4".repeat(32)))] {
        let mut changed = serde_json::to_value(&binding).unwrap();
        *changed.pointer_mut(path).unwrap() = replacement;
        let changed = serde_json::from_value(changed).unwrap();
        assert_eq!(store::invoke(&mut fixture.connection, &fixture.source, &actor, SharedRoomCall::MapPart(request.clone()), NOW,
            || require_map_write_binding(&binding, &changed)).err(), Some("remote.request_context_changed"));
        assert_eq!(fixture.world(), original);
        assert_eq!(fixture.connection.query_row::<i64,_,_>("SELECT count(*) FROM replays", [], |row| row.get(0)).unwrap(), 0);
        assert_eq!(fixture.connection.query_row::<i64,_,_>("SELECT count(*) FROM world_parts", [], |row| row.get(0)).unwrap(), 0);
    }
    let saved = store::invoke(&mut fixture.connection, &fixture.source, &actor, SharedRoomCall::MapPart(request.clone()), NOW,
        || require_map_write_binding(&binding, &binding)).unwrap();
    assert_eq!(saved.0["progress"]["revision"], 2);
    assert_eq!(fixture.invoke(&actor, SharedRoomCall::MapPart(request)).unwrap().1, Some(IdempotencyResultOrigin::Reused));
}

#[test]
fn returned_native_commit_guard_outlives_sqlite_commit() {
    use std::sync::{Arc, atomic::{AtomicU64, Ordering}};
    struct ObserveCommit { path: std::path::PathBuf, observed: Arc<AtomicU64> }
    impl Drop for ObserveCommit {
        fn drop(&mut self) {
            let connection = Connection::open(&self.path).unwrap();
            let revision: u64 = connection.query_row("SELECT revision FROM documents WHERE channel='published'", [], |row| row.get(0)).unwrap();
            self.observed.store(revision, Ordering::SeqCst);
        }
    }
    let path = std::env::temp_dir().join(format!("yichen-pixel-commit-{}.sqlite3", crate::ipc::random_hex(12).unwrap()));
    let observed = Arc::new(AtomicU64::new(0));
    let mut fixture = Fixture::new();
    fixture.connection = Connection::open(&path).unwrap();
    fixture.connection.execute_batch(SCHEMA).unwrap();
    store::upgrade(&fixture.connection).unwrap();
    fixture.initialize();
    let actor = fixture.member.clone();
    let mut own = fixture.own_map(); own["name"] = json!("Guarded commit");
    let request = part(&encoded_patch(&own), &own, 1, 90, 91);
    store::invoke(&mut fixture.connection, &fixture.source, &actor, SharedRoomCall::MapPart(request), NOW,
        || Ok(ObserveCommit { path: path.clone(), observed: Arc::clone(&observed) })).unwrap();
    assert_eq!(observed.load(Ordering::SeqCst), 2, "the guard must drop after the transaction is externally visible");
    drop(fixture);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn partial_upload_is_bound_to_actual_member_workspace_map_and_current_publication() {
    let mut fixture = Fixture::new();
    fixture.initialize();
    let actor = fixture.member.clone();
    let mut own = fixture.own_map();
    own["name"] = json!("Two parts");
    let encoded = encoded_patch(&own);
    let midpoint = encoded.len() / 2;
    assert!(encoded.is_ascii());
    let mut first = part(&encoded, &own, 1, 30, 40);
    first.part_count = 2;
    first.fragment = encoded[..midpoint].into();
    fixture.invoke(&actor, SharedRoomCall::MapPart(first.clone())).unwrap();
    let mut last = first.clone();
    last.part_index = 1;
    last.mutation_id = format!("{:032x}", 31);
    last.fragment = encoded[midpoint..].into();
    let other = member('c', 'e', "Other");
    assert_eq!(fixture.invoke(&other, SharedRoomCall::MapPart(last.clone())).err(), Some("pixel_room.map_edit_denied"));
    assert_eq!(fixture.invoke(&other, SharedRoomCall::Abort(SharedMapAbort { mutation_id: format!("{:032x}", 32),
        upload_id: first.upload_id.clone() })).err(), Some("pixel_room.upload_forbidden"));
    let mut native_map = last.clone();
    native_map.map_id = fixture.world()["maps"][0]["id"].as_str().unwrap().into();
    assert_eq!(fixture.invoke(&actor, SharedRoomCall::MapPart(native_map)).err(), Some("pixel_room.map_edit_denied"));
    store::initialize(&mut fixture.connection, &fixture.source, &other, || Ok(())).unwrap();
    assert_eq!(fixture.invoke(&actor, SharedRoomCall::MapPart(last)).err(), Some("pixel_room.revision_conflict"));
    fixture.invoke(&actor, SharedRoomCall::Abort(SharedMapAbort { mutation_id: format!("{:032x}", 33),
        upload_id: first.upload_id })).unwrap();
    assert_eq!(fixture.connection.query_row::<i64,_,_>("SELECT count(*) FROM world_parts", [], |row| row.get(0)).unwrap(), 0);
}

#[test]
fn schema4_upgrade_preserves_original_documents_assets_and_replays_and_future_version_is_refused() {
    let fixture = Fixture::new();
    restore_schema4_fixture(&fixture.connection);
    fixture.connection.execute_batch("INSERT INTO documents VALUES('draft',9,'untouched original bytes');
        INSERT INTO replays VALUES('native-key','native-fingerprint','{}',1900000009999);
        INSERT INTO assets VALUES('11111111111111111111111111111111','image/png','owned.png',1,1,x'00',NULL);").unwrap();
    store::upgrade(&fixture.connection).unwrap();
    assert_eq!(fixture.connection.query_row::<u32,_,_>("PRAGMA user_version", [], |row| row.get(0)).unwrap(), 5);
    assert_eq!(fixture.connection.query_row::<String,_,_>("SELECT world_json FROM documents", [], |row| row.get(0)).unwrap(), "untouched original bytes");
    assert_eq!(fixture.connection.query_row::<String,_,_>("SELECT fingerprint FROM replays", [], |row| row.get(0)).unwrap(), "native-fingerprint");
    assert_eq!(fixture.connection.query_row::<Vec<u8>,_,_>("SELECT bytes FROM assets", [], |row| row.get(0)).unwrap(), vec![0]);
    store::upgrade(&fixture.connection).unwrap();
    fixture.connection.execute_batch("PRAGMA user_version=7;").unwrap();
    assert_eq!(store::upgrade(&fixture.connection), Err("pixel_room.future_version"));
    assert_eq!(fixture.connection.query_row::<i64,_,_>("SELECT count(*) FROM replays", [], |row| row.get(0)).unwrap(), 1);
}

#[test]
fn client_fields_cannot_select_member_identity_and_native_upload_cannot_borrow_member_intent() {
    assert!(serde_json::from_value::<SharedMapPart>(json!({"mutation_id":"a".repeat(32),"upload_id":"b".repeat(32),
        "map_id":"home","expected_revision":0,"part_index":0,"part_count":1,"total_byte_length":2,"fragment":"{}",
        "member_id":"c".repeat(32)})).is_err());
    let mut fixture = Fixture::new();
    fixture.initialize();
    let actor = fixture.member.clone();
    let own = fixture.own_map();
    let mut first = part("{}", &own, 1, 50, 60);
    first.part_count = 2;
    first.fragment = "{".into();
    fixture.invoke(&actor, SharedRoomCall::MapPart(first.clone())).unwrap();
    let native: super::super::super::WorldPart = serde_json::from_value(json!({
        "mutation_id":format!("{:032x}",51),"upload_id":first.upload_id,"mode":"draft","expected_revision":1,
        "part_index":1,"part_count":2,"total_byte_length":2,"fragment":"}"})).unwrap();
    let tx = fixture.connection.transaction().unwrap();
    assert_eq!(super::super::super::write_world_part(&tx, &fixture.source, native, NOW).err(), Some("pixel_room.upload_offset_conflict"));
}
