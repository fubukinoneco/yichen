use super::*;

pub(super) fn prove_new_file_manifest_original_restore_and_owner_management(fixture: &fixture::Fixture,
    manager: &Arc<LocalFileManager>, owner: &TrustedFileActor, remote: &TrustedFileActor,
    owner_root: &LocalFileEntryView, destination: &LocalFileEntryView, private_path: &std::path::Path) {
    fs::write(fixture.files.join("plain.bin"), b"owned-file-body").unwrap();
    let file = child(manager, owner, owner_root, "plain.bin", 1100);
    let deleted = manager.mutate(owner, &delete("file.delete.original", &file), 1101).unwrap();
    assert_eq!(deleted.state, LocalFileEffectState::Applied);
    let manifest: serde_json::Value = fixture.connect_file().query_one(
        "SELECT manifest_json FROM yichen_local_files.directory_effects WHERE operation_id='file.delete.original'", &[]).unwrap().get(0);
    assert_eq!(manifest["kind"], "file_recycle_set"); assert_eq!(manifest["item_count"], 1);
    assert!(manifest["private"]["created"]["creation_time"].as_i64().unwrap() > 0);
    let current = recycled(manager, owner, "file.delete.original");
    assert_eq!(current.kind, LocalFileEntryKind::File); assert_eq!(current.availability, LocalFileRecycleAvailability::Available);
    assert_eq!(PathBuf::from(&current.original_location), fixture.files.join("plain.bin"));
    let original_request = LocalFileRecycleRestoreOriginalRequest { operation_id: "file.restore.original".into(),
        recycle_id: current.recycle_id.clone(), expected_revision: current.revision.clone() };
    let (denied, denied_work) = yichen_file_worker::observe_worker_reads(|| manager.restore_recycle_original(remote, &original_request, 1102));
    assert_eq!(denied, Err(FileError::Denied)); assert_eq!(denied_work.ipc_requests, 0);
    let restored = manager.restore_recycle_original(owner, &original_request, 1103).unwrap();
    assert_eq!(restored.state, LocalFileEffectState::Applied);
    assert_eq!(fs::read(fixture.files.join("plain.bin")).unwrap(), b"owned-file-body");
    let (replayed, replay_work) = yichen_file_worker::observe_worker_reads(|| manager.restore_recycle_original(owner, &original_request, 1104));
    assert_eq!(replayed.unwrap(), restored); assert_eq!(replay_work.ipc_requests, 0);
    assert_eq!(manager.lookup_effect(owner, "file.delete.original").unwrap().unwrap(), deleted);

    let file = child(manager, owner, owner_root, "plain.bin", 1110);
    manager.mutate(owner, &delete("file.delete.collision", &file), 1111).unwrap();
    let current = recycled(manager, owner, "file.delete.collision");
    fs::write(fixture.files.join("plain.bin"), b"unrelated-existing-target").unwrap();
    let refused = manager.restore_recycle_original(owner, &LocalFileRecycleRestoreOriginalRequest {
        operation_id: "file.restore.collision".into(), recycle_id: current.recycle_id.clone(), expected_revision: current.revision.clone() }, 1112);
    assert_eq!(refused, Err(FileError::Conflict));
    let refused = manager.lookup_effect(owner, "file.restore.collision").unwrap().unwrap();
    assert_eq!(refused.state, LocalFileEffectState::Rejected); assert_eq!(refused.failure, Some(LocalFileEffectFailure::Conflict));
    assert_eq!(fs::read(fixture.files.join("plain.bin")).unwrap(), b"unrelated-existing-target");
    assert_eq!(fs::read(private_path.join(&current.recycle_id)).unwrap(), b"owned-file-body");
    assert_eq!(restore(manager, owner, &current, destination, "file.restore.selected", "restored-file.bin", 1113).state, LocalFileEffectState::Applied);
    assert_eq!(fs::read(fixture.files.join("destination/restored-file.bin")).unwrap(), b"owned-file-body");

    fs::create_dir(fixture.files.join("file-parent")).unwrap();
    fs::write(fixture.files.join("file-parent/child.bin"), b"original-parent-proof").unwrap();
    let parent = child(manager, owner, owner_root, "file-parent", 1120);
    let file = child(manager, owner, &parent, "child.bin", 1121);
    manager.mutate(owner, &delete("file.delete.parent", &file), 1122).unwrap();
    let current = recycled(manager, owner, "file.delete.parent");
    fs::rename(fixture.files.join("file-parent"), fixture.files.join("file-parent-held")).unwrap();
    let refusal = manager.restore_recycle_original(owner, &LocalFileRecycleRestoreOriginalRequest {
        operation_id: "file.restore.missing-parent".into(), recycle_id: current.recycle_id.clone(), expected_revision: current.revision.clone() }, 1123);
    assert!(matches!(refusal, Err(FileError::NotFound | FileError::StaleReference)));
    assert!(!fixture.files.join("file-parent").exists(), "restore never recreates an original parent");
    fs::create_dir(fixture.files.join("file-parent")).unwrap();
    assert_eq!(manager.restore_recycle_original(owner, &LocalFileRecycleRestoreOriginalRequest {
        operation_id: "file.restore.replaced-parent".into(), recycle_id: current.recycle_id.clone(), expected_revision: current.revision.clone() }, 1124), Err(FileError::StaleReference));
    assert_eq!(restore(manager, owner, &current, destination, "file.restore.new-parent", "child-returned.bin", 1125).state, LocalFileEffectState::Applied);
    assert_eq!(fs::read(fixture.files.join("destination/child-returned.bin")).unwrap(), b"original-parent-proof");

    fs::write(fixture.files.join("purge-file.bin"), b"owned-purge-body").unwrap();
    let file = child(manager, owner, owner_root, "purge-file.bin", 1130);
    manager.mutate(owner, &delete("file.delete.purge", &file), 1131).unwrap();
    let current = recycled(manager, owner, "file.delete.purge");
    let purge_request = request("file.purge", &current);
    let cleared = manager.purge_recycle(owner, &purge_request, &mut continue_purge, 1132).unwrap();
    assert!(matches!(cleared.outcome, Some(LocalFileRecyclePurgeOutcome::Completed { removed: 1, .. })));
    assert_eq!(cleared.progress.manifested, 1); assert!(!private_path.join(&current.recycle_id).exists());
    let (replay, replay_work) = yichen_file_worker::observe_worker_reads(|| manager.purge_recycle(owner, &purge_request, &mut continue_purge, 1133));
    assert_eq!(replay.unwrap(), cleared); assert_eq!(replay_work.ipc_requests, 0);

    fs::write(fixture.files.join("unknown-file.bin"), b"owned-unknown-body").unwrap();
    let file = child(manager, owner, owner_root, "unknown-file.bin", 1134);
    let original_unknown = delete("file.delete.unknown", &file);
    let failure = FileReceiptFailure::install(fixture);
    assert_eq!(manager.mutate(owner, &original_unknown, 1135), Err(FileError::EffectUncertain)); drop(failure);
    let unknown = manager.lookup_effect(owner, "file.delete.unknown").unwrap().unwrap();
    assert_eq!(unknown.state, LocalFileEffectState::ReconcileRequired);
    let unknown_token: String = fixture.connect_file().query_one(
        "SELECT manifest_json->>'recycle_id' FROM yichen_local_files.directory_effects WHERE operation_id='file.delete.unknown'", &[]).unwrap().get(0);
    assert_eq!(fs::read(private_path.join(&unknown_token)).unwrap(), b"owned-unknown-body");
    let (same, no_native) = yichen_file_worker::observe_worker_reads(|| manager.mutate(owner, &original_unknown, 1136));
    assert_eq!(same, Err(FileError::EffectUncertain)); assert_eq!(no_native.ipc_requests, 0);
    assert!(!manager.list_recycle(owner, None, 64).unwrap().entries.iter().any(|entry| entry.operation_id == "file.delete.unknown"));
    let (refused, no_native) = yichen_file_worker::observe_worker_reads(|| manager.purge_recycle(owner,
        &LocalFileRecyclePurgeRequest { operation_id: "file.unknown.forbidden-purge".into(), recycle_id: unknown_token.clone(), expected_revision: "0".repeat(64) },
        &mut continue_purge, 1137));
    assert_eq!(refused, Err(FileError::StaleReference)); assert_eq!(no_native.ipc_requests, 0);
    let (refused, no_native) = yichen_file_worker::observe_worker_reads(|| manager.restore_recycle_original(owner,
        &LocalFileRecycleRestoreOriginalRequest { operation_id: "file.unknown.forbidden-restore".into(), recycle_id: unknown_token, expected_revision: "0".repeat(64) }, 1138));
    assert_eq!(refused, Err(FileError::StaleReference)); assert_eq!(no_native.ipc_requests, 0);

    fs::write(fixture.files.join("legacy-proof.bin"), b"owned-unsupported-body").unwrap();
    let file = child(manager, owner, owner_root, "legacy-proof.bin", 1140);
    manager.mutate(owner, &delete("file.delete.unsupported", &file), 1141).unwrap();
    let current = recycled(manager, owner, "file.delete.unsupported");
    let mut sql = fixture.connect_file();
    let row = sql.query_one("SELECT e.intent_json,e.evidence_json->'actual' FROM yichen_local_files.effects e WHERE operation_id='file.delete.unsupported'", &[]).unwrap();
    let payload: serde_json::Value = row.get(0); let actual: serde_json::Value = row.get(1);
    let legacy = serde_json::json!({"intent":{"root":payload["source"]["root_id"],"generation":payload["source"]["generation"],
        "source":payload["source"],"parent":payload["parent"],"name":payload["name"],"recycle_id":current.recycle_id},"actual":actual});
    let mut tx = sql.transaction().unwrap();
    tx.execute("UPDATE yichen_local_files.effects SET evidence_json=$1 WHERE operation_id='file.delete.unsupported'", &[&legacy]).unwrap();
    tx.execute("DELETE FROM yichen_local_files.directory_effect_items WHERE operation_id='file.delete.unsupported'", &[]).unwrap();
    tx.execute("DELETE FROM yichen_local_files.directory_effects WHERE operation_id='file.delete.unsupported'", &[]).unwrap(); tx.commit().unwrap();
    let (unsupported, metadata_work) = yichen_file_worker::observe_worker_reads(|| manager.list_recycle(owner, None, 64));
    let unsupported = unsupported.unwrap().entries.into_iter().find(|entry| entry.operation_id == "file.delete.unsupported").unwrap();
    assert_eq!(unsupported.availability, LocalFileRecycleAvailability::UnsupportedEvidence);
    assert_eq!(metadata_work.commands.list_requests, 0); assert_eq!(metadata_work.commands.range_reads, 0);
    let (refused, no_native) = yichen_file_worker::observe_worker_reads(|| manager.restore_recycle_original(owner,
        &LocalFileRecycleRestoreOriginalRequest { operation_id: "file.unsupported.restore".into(), recycle_id: unsupported.recycle_id.clone(), expected_revision: unsupported.revision.clone() }, 1142));
    assert_eq!(refused, Err(FileError::StaleReference)); assert_eq!(no_native.ipc_requests, 0);
    let (refused, no_native) = yichen_file_worker::observe_worker_reads(|| manager.purge_recycle(owner,
        &request("file.unsupported.purge", &unsupported), &mut continue_purge, 1143));
    assert_eq!(refused, Err(FileError::StaleReference)); assert_eq!(no_native.ipc_requests, 0);
    assert_eq!(fs::read(private_path.join(&unsupported.recycle_id)).unwrap(), b"owned-unsupported-body");
    assert_eq!(late_write(manager, owner, destination, "file.after-unsupported", 1144).state, LocalFileEffectState::Applied);
}

struct FileReceiptFailure(postgres::Client);
impl FileReceiptFailure {
    fn install(fixture: &fixture::Fixture) -> Self {
        let mut sql = fixture.connect_file();
        sql.batch_execute("CREATE FUNCTION yichen_local_files.reject_new_file_recycle_receipt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id='file.delete.unknown' AND NEW.state='applied' THEN RAISE EXCEPTION 'owned fixture rejects original file receipt after native recycle'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_new_file_recycle_receipt BEFORE UPDATE ON yichen_local_files.effects FOR EACH ROW EXECUTE FUNCTION yichen_local_files.reject_new_file_recycle_receipt();").unwrap(); Self(sql)
    }
}
impl Drop for FileReceiptFailure {
    fn drop(&mut self) {
        if let Err(error) = self.0.batch_execute("DROP TRIGGER IF EXISTS reject_new_file_recycle_receipt ON yichen_local_files.effects; DROP FUNCTION IF EXISTS yichen_local_files.reject_new_file_recycle_receipt();") {
            eprintln!("owned file receipt fixture cleanup failed: {error}");
        }
    }
}
