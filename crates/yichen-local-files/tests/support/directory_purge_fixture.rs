use super::*;

pub(super) fn owner(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner { owner_id: a.owner_person.clone(), personal_workspace_id: "personal-fixture".into(), device_id: a.device.clone() }
}
pub(super) fn member(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::ServerMember { workspace_id: a.workspace.clone(), session_id: "4".repeat(32),
        member_id: a.member.clone(), device_id: a.device.clone(), connection_epoch: 1 }
}
pub(super) fn children(manager: &LocalFileManager, actor: &TrustedFileActor, parent: &LocalFileEntryView, now: u64)
    -> Vec<LocalFileEntryView> {
    let mut result = Vec::new(); let mut cursor = None;
    loop {
        let page = manager.list(actor, &LocalFileListRequest { directory_ref: parent.entry_ref.clone(), cursor, page_size: 64 }, now).unwrap();
        result.extend(page.entries); cursor = page.next_cursor;
        if cursor.is_none() { return result; }
    }
}
pub(super) fn child(manager: &LocalFileManager, actor: &TrustedFileActor, parent: &LocalFileEntryView, name: &str, now: u64)
    -> LocalFileEntryView {
    children(manager, actor, parent, now).into_iter().find(|entry| entry.display_name == name).unwrap()
}
pub(super) fn bind(manager: &LocalFileManager, actor: &TrustedFileActor, entry: &LocalFileEntryView, operation: &str, now: u64)
    -> LocalFileDirectoryTarget {
    manager.register_directory_binding(actor, &LocalFileDirectoryBindingRequest { operation_id: operation.into(),
        directory_ref: entry.entry_ref.clone(), expected_revision: entry.revision.clone(), display_name: operation.into() }, now).unwrap().target.unwrap()
}
pub(super) fn rule(id: &str, target: &LocalFileDirectoryTarget, actions: Vec<ServerFileAction>) -> ServerFileAuthorizationRule {
    ServerFileAuthorizationRule { rule_id: id.into(), root_id: target.root_id.clone(), root_security_generation: target.root_security_generation,
        definition_version: target.definition_version, directory_anchor: target.directory_anchor.clone(), include_descendants: true, allow: actions, deny: vec![] }
}
pub(super) fn delete(operation: &str, source: &LocalFileEntryView) -> LocalFileMutationRequest {
    LocalFileMutationRequest { operation_id: operation.into(), mutation: LocalFileMutation::Delete {
        entry_ref: source.entry_ref.clone(), expected_revision: source.revision.clone() } }
}
pub(super) fn recycled(manager: &LocalFileManager, actor: &TrustedFileActor, original: &str) -> LocalFileRecycleEntry {
    manager.list_recycle(actor, None, 64).unwrap().entries.into_iter().find(|entry| entry.operation_id == original).unwrap()
}
pub(super) fn request(operation: &str, entry: &LocalFileRecycleEntry) -> LocalFileRecyclePurgeRequest {
    LocalFileRecyclePurgeRequest { operation_id: operation.into(), recycle_id: entry.recycle_id.clone(), expected_revision: entry.revision.clone() }
}
pub(super) fn continue_purge(_: &LocalFileRecyclePurgeProgress) -> LocalFileRecyclePurgeControl { LocalFileRecyclePurgeControl::Continue }
pub(super) fn restore(manager: &LocalFileManager, actor: &TrustedFileActor, entry: &LocalFileRecycleEntry,
    destination: &LocalFileEntryView, operation: &str, name: &str, now: u64) -> LocalFileEffectReceipt {
    manager.restore_recycle(actor, &LocalFileRecycleRestoreRequest { operation_id: operation.into(), recycle_id: entry.recycle_id.clone(),
        expected_revision: entry.revision.clone(), parent_ref: destination.entry_ref.clone(), name: name.into() }, now).unwrap()
}
pub(super) fn original_row(fixture: &fixture::Fixture, operation: &str) -> serde_json::Value {
    fixture.connect_file().query_one("SELECT to_jsonb(e) FROM yichen_local_files.effects e WHERE operation_id=$1", &[&operation]).unwrap().get(0)
}
pub(super) fn source_rows(fixture: &fixture::Fixture, operation: &str) -> Vec<serde_json::Value> {
    fixture.connect_file().query("SELECT item_json FROM yichen_local_files.directory_effect_items WHERE operation_id=$1 ORDER BY ordinal",
        &[&operation]).unwrap().into_iter().map(|row| row.get(0)).collect()
}
pub(super) fn late_write(manager: &LocalFileManager, actor: &TrustedFileActor, destination: &LocalFileEntryView, operation: &str, now: u64)
    -> LocalFileEffectReceipt {
    manager.mutate(actor, &LocalFileMutationRequest { operation_id: operation.into(), mutation: LocalFileMutation::CreateFile {
        parent_ref: destination.entry_ref.clone(), name: format!("{operation}.bin") } }, now).unwrap()
}
pub(super) fn idle(manager: &LocalFileManager) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let state = manager.native_worker_snapshot().unwrap();
        if state.active_reads == 0 && !state.active_write && state.retained_objects == 0 { return; }
        assert!(Instant::now() < deadline, "owned purge handles did not release: {state:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}
pub(super) fn stop(manager: Arc<LocalFileManager>) -> u128 {
    let lifecycle = manager.native_lifecycle(); lifecycle.request_stop(); let started = Instant::now();
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    assert!(lifecycle.actual_exit()); let elapsed = started.elapsed().as_micros(); drop(manager);
    let deadline = Instant::now() + Duration::from_secs(3);
    while lifecycle.snapshot().is_some_and(|snapshot| snapshot.host_io_threads != 0 || snapshot.host_supervisor_threads != 0) {
        assert!(Instant::now() < deadline, "owned purge worker host threads did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
    elapsed
}

pub(super) struct NativeStepReceiptFailure(postgres::Client);
impl NativeStepReceiptFailure {
    pub fn install(fixture: &fixture::Fixture) -> Self {
        let mut sql = fixture.connect_file();
        sql.batch_execute("CREATE FUNCTION yichen_local_files.reject_purge_step_receipt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id='purge.unknown' AND NEW.phase='source_purged' AND NEW.item_json->>'kind'='purge_entry' THEN RAISE EXCEPTION 'owned fixture rejects original single native purge retirement receipt'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_purge_step_receipt BEFORE UPDATE ON yichen_local_files.directory_effect_items FOR EACH ROW EXECUTE FUNCTION yichen_local_files.reject_purge_step_receipt();").unwrap();
        Self(sql)
    }
}
impl Drop for NativeStepReceiptFailure {
    fn drop(&mut self) {
        if let Err(error) = self.0.batch_execute("DROP TRIGGER IF EXISTS reject_purge_step_receipt ON yichen_local_files.directory_effect_items; DROP FUNCTION IF EXISTS yichen_local_files.reject_purge_step_receipt();") {
            eprintln!("owned purge receipt fixture cleanup failed: {error}");
        }
    }
}
