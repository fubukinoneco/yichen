use super::*;

fn component(name: &str, id: u8) -> BoundComponent {
    BoundComponent { name: name.encode_utf16().collect(), creation_time: Some(i64::from(id)),
        identity: StoredIdentity::WindowsFileId128 { volume: 1, file_id: [id; 16] } }
}
fn entry(path: Vec<BoundComponent>, id: u8) -> BoundEntry {
    BoundEntry { root_id: "root".into(), generation: 1, path, snapshot: StoredSnapshot {
        identity: component("", id).identity, directory: true, length: 0, creation_time: i64::from(id),
        last_write_time: 1, change_time: 1, attributes: 0x10 }, directory_bindings: BTreeMap::new(), root_publication: None }
}
fn digest(value: &Value) -> String { hex(&Sha256::digest(serde_json::to_vec(value).unwrap())) }

struct Fixture {
    original: DirectoryRecyclePlan,
    original_digest: String,
    original_snapshot: StoredSnapshot,
    source_after: Value,
    proof: Value,
    current: BoundEntry,
}
impl Fixture {
    fn new() -> Self {
        let original = DirectoryRecyclePlan { version: 1, kind: "directory_recycle_set".into(),
            source: entry(vec![component("source", 2)], 2), source_parent: entry(vec![], 1),
            private: PrivateControlReservation { location: PrivateControlLocation::BoundRoot { root_id: "root".into(), root_generation: 1 },
                parent: StoredDirectoryIdentityProof { identity: component("", 1).identity, creation_time: 1 },
                name_utf16: ".yichen-private-test".encode_utf16().collect(),
                created: Some(StoredDirectoryIdentityProof { identity: component("", 9).identity, creation_time: 9 }) },
            recycle_id: "c".repeat(64), source_anchor: "a".repeat(64), item_count: 3, catalog_pending: false, delete_scope: None };
        let original_digest = digest(&serde_json::to_value(&original).unwrap());
        let mut original_snapshot = original.source.snapshot;
        original_snapshot.last_write_time = 10; original_snapshot.change_time = 10;
        let original_entry = recycled_entry(&original, original_snapshot).unwrap();
        let source_before = json!({"anchor_id":original.source_anchor,"state":"recycled","directory":true,
            "root_id":"root","root_generation":1,"location_revision":3,
            "binding_json":{"version":1,"identity":original_snapshot.identity,"creation_time":original_snapshot.creation_time},
            "location_json":{"version":1,"entry":original_entry,"display_name":"source","registered_sequence":1},
            "pending_catalog_actor":null,"pending_catalog_operation":null,"permission_binding_version":1,"permission_retired_at":9});
        let mut selected = original_entry;
        selected.snapshot.last_write_time = 11; selected.snapshot.change_time = 11;
        let plan = DirectoryPurgePlan { version: 1, kind: "directory_recycle_purge".into(),
            recycled_actor: "b".repeat(64), recycled_operation: "delete.original".into(),
            recycled_manifest_digest: original_digest.clone(), source: selected.clone(),
            private: original.private.clone(), recycle_id: original.recycle_id.clone(),
            source_anchor: original.source_anchor.clone(), metadata_count: 3 };
        let manifest = serde_json::to_value(&plan).unwrap();
        let request = LocalFileRecyclePurgeRequest { operation_id: "purge.known-partial".into(),
            recycle_id: original.recycle_id.clone(), expected_revision: object_revision(selected.snapshot) };
        let request_digest = hex(&Sha256::digest(serde_json::to_vec(&request).unwrap()));
        let mut current = selected.clone();
        current.snapshot.last_write_time = 12; current.snapshot.change_time = 12;
        let progress = LocalFileRecyclePurgeProgress { manifested: 5, removed: 2, inventory_complete: true };
        let outcome = LocalFileRecyclePurgeOutcome::Partial { removed: 2, manifested: 5,
            reason: LocalFileRecyclePurgeReason::VersionChanged, remaining_revision: object_revision(current.snapshot) };
        let receipt = LocalFileEffectReceipt { operation_id: request.operation_id.clone(), state: LocalFileEffectState::Applied,
            accepted_sequence: Some(88), failure: None, entry: None, recycle_id: None };
        let mut source_after = source_before.clone();
        source_after["location_revision"] = json!(4);
        source_after["location_json"]["entry"] = serde_json::to_value(&current).unwrap();
        let proof = json!({"manifest":manifest,"manifest_digest":digest(&manifest),"actor":"d".repeat(64),
            "operation":request.operation_id,"request_digest":request_digest,
            "sequence":88,"receipt":receipt,"source_before":source_before,
            "intent":{"kind":"directory_recycle_purge","source":selected,"recycle_id":plan.recycle_id,
                "recycled_actor":plan.recycled_actor,"recycled_operation":plan.recycled_operation,
                "recycled_manifest_digest":plan.recycled_manifest_digest},
            "evidence":{"directory_purge":manifest,"purge_progress":progress,"purge_outcome":outcome,"remaining_root":current.snapshot}});
        Self { original, original_digest, original_snapshot, source_after, proof, current }
    }
    fn read(&self, proof: Option<Value>, source: &Value) -> Result<BoundEntry, FileError> {
        current_recycled_source(&self.original, &"b".repeat(64), "delete.original", &self.original_digest,
            self.original_snapshot, source, proof)
    }
}

#[test]
fn known_partial_uses_only_same_original_receipt_and_full_metadata_cas() {
    let fixture = Fixture::new();
    let historical = serde_json::to_value(&fixture.original).unwrap();
    let current = fixture.read(Some(fixture.proof.clone()), &fixture.source_after).unwrap();
    assert!(current == fixture.current);
    assert_eq!(historical, serde_json::to_value(&fixture.original).unwrap());
    assert_ne!(current.snapshot, fixture.original_snapshot);
    assert!(fixture.read(None, &fixture.source_after).is_err());
    let mut source = fixture.source_after.clone(); source["location_revision"] = json!(5);
    assert!(fixture.read(Some(fixture.proof.clone()), &source).is_err());
    let mut source = fixture.source_after.clone(); source["unproven_column"] = json!(true);
    assert!(fixture.read(Some(fixture.proof.clone()), &source).is_err());
    let mut cancelled = fixture.proof.clone();
    cancelled["evidence"]["purge_outcome"] = json!(LocalFileRecyclePurgeOutcome::Cancelled {
        removed: 2, manifested: 5, remaining_revision: object_revision(current.snapshot) });
    assert!(fixture.read(Some(cancelled), &fixture.source_after).is_ok());
}

#[test]
fn partial_proof_cannot_promote_unknown_or_borrow_actor_operation_sequence_or_old_rules() {
    let fixture = Fixture::new();
    for (pointer, value) in [
        ("/receipt/state", json!("reconcile_required")), ("/receipt/operation_id", json!("purge.other")),
        ("/receipt/accepted_sequence", json!(87)), ("/sequence", json!(89)), ("/receipt/failure", json!("denied")),
        ("/manifest_digest", json!("e".repeat(64))), ("/actor", json!("visitor")), ("/request_digest", json!("f".repeat(64))),
        ("/intent/recycled_operation", json!("delete.other")), ("/evidence/directory_purge/version", json!(2)),
        ("/evidence/purge_progress/removed", json!(1)), ("/evidence/purge_progress/inventory_complete", json!(false)),
        ("/evidence/purge_outcome/state", json!("completed")), ("/evidence/remaining_root/creation_time", json!(3)),
        ("/evidence/remaining_root/attributes", json!(0x410)), ("/source_before/pending_catalog_actor", json!("e".repeat(64))),
        ("/source_before/permission_retired_at", Value::Null),
    ] {
        let mut changed = fixture.proof.clone();
        *changed.pointer_mut(pointer).unwrap() = value;
        assert!(fixture.read(Some(changed), &fixture.source_after).is_err(), "{pointer}");
    }
    for pointer in ["/recycled_actor", "/recycled_operation", "/recycled_manifest_digest"] {
        let mut changed = fixture.proof.clone();
        *changed["manifest"].pointer_mut(pointer).unwrap() = json!("e".repeat(64));
        changed["manifest_digest"] = json!(digest(&changed["manifest"]));
        assert!(fixture.read(Some(changed), &fixture.source_after).is_err(), "{pointer}");
    }
}

#[test]
fn purge_terminal_projection_never_calls_partial_or_unknown_complete() {
    let progress = LocalFileRecyclePurgeProgress { manifested: 4, removed: 2, inventory_complete: true };
    let snapshot = entry(vec![], 1).snapshot;
    let partial = LocalFileRecyclePurgeOutcome::Partial { removed: 2, manifested: 4,
        reason: LocalFileRecyclePurgeReason::NotEmpty, remaining_revision: object_revision(snapshot) };
    assert!(storage::validate_terminal(&progress, &partial, Some(snapshot)).is_ok());
    assert!(storage::validate_terminal(&progress, &LocalFileRecyclePurgeOutcome::Completed { removed: 2, quarantined_metadata: 0 }, None).is_err());
    assert!(storage::validate_terminal(&progress, &LocalFileRecyclePurgeOutcome::ReconcileRequired, Some(snapshot)).is_err());
}
