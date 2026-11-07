use super::*;
use sha2::{Digest, Sha256};
use std::sync::{Condvar, mpsc};

const ACCEPTED_OPERATION: &str = "admission.accepted";
const UNKNOWN_OPERATION: &str = "admission.unknown";

fn owner(fixture: &fixture::Fixture) -> TrustedFileActor {
    local_actor(&fixture.authorization)
}
pub(super) fn local_actor(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner { owner_id: a.owner_person.clone(),
        personal_workspace_id: "personal-fixture".into(), device_id: a.device.clone() }
}
pub(super) fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
fn mkdir(operation: &str, parent: &LocalFileEntryView, name: &str) -> LocalFileMutationRequest {
    LocalFileMutationRequest { operation_id: operation.into(), mutation: LocalFileMutation::Mkdir {
        parent_ref: parent.entry_ref.clone(), name: name.into() } }
}
fn original(fixture: &fixture::Fixture, operation: &str) -> serde_json::Value {
    fixture.connect_file().query_one(
        "SELECT jsonb_build_object('effect',to_jsonb(e),'queue',to_jsonb(q)) FROM yichen_local_files.effects e LEFT JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE e.operation_id=$1",
        &[&operation]).unwrap().get(0)
}
fn next_sequence(fixture: &fixture::Fixture) -> i64 {
    fixture.connect_file().query_one(
        "SELECT next_sequence FROM yichen_local_files.effect_sequence WHERE singleton=true", &[]).unwrap().get(0)
}
fn anchor_count(fixture: &fixture::Fixture) -> i64 {
    fixture.connect_file().query_one("SELECT COUNT(*) FROM yichen_local_files.entity_anchors", &[]).unwrap().get(0)
}
fn assert_rejected(fixture: &fixture::Fixture, receipt: &LocalFileEffectReceipt, kind: &str) {
    assert_eq!(receipt.state, LocalFileEffectState::Rejected);
    assert_eq!(receipt.failure, Some(LocalFileEffectFailure::InvalidRequest));
    assert_eq!(receipt.accepted_sequence, None);
    assert!(receipt.entry.is_none() && receipt.recycle_id.is_none());
    let row = original(fixture, &receipt.operation_id);
    assert!(row["queue"].is_null());
    assert_eq!(row["effect"]["state"], "rejected");
    assert!(row["effect"]["evidence_json"].is_null());
    assert_eq!(row["effect"]["receipt_json"], serde_json::to_value(receipt).unwrap());
    let payload = &row["effect"]["intent_json"];
    assert_eq!(payload.as_object().unwrap().len(), 1);
    assert_eq!(payload["request_admission"]["version"], 1);
    assert_eq!(payload["request_admission"]["kind"], kind);
    assert_eq!(payload["request_admission"]["operation_id"], receipt.operation_id);
    assert_eq!(payload["request_admission"]["request_digest"], row["effect"]["request_digest"]);
}

#[derive(Default)]
struct EffectBlock {
    armed: AtomicBool,
    entered: Mutex<Option<mpsc::SyncSender<()>>>,
    released: Mutex<bool>,
    changed: Condvar,
}
impl EffectBlock {
    fn arm(&self) -> mpsc::Receiver<()> {
        let (send, receive) = mpsc::sync_channel(1);
        *self.entered.lock().unwrap() = Some(send);
        *self.released.lock().unwrap() = false;
        assert!(!self.armed.swap(true, Ordering::SeqCst));
        receive
    }
    fn before_original_fence(&self) -> Result<(), FileError> {
        if !self.armed.swap(false, Ordering::SeqCst) { return Ok(()); }
        self.entered.lock().map_err(|_| FileError::Unavailable)?.take()
            .ok_or(FileError::Unavailable)?.send(()).map_err(|_| FileError::Unavailable)?;
        let released = self.released.lock().map_err(|_| FileError::Unavailable)?;
        let (released, _) = self.changed.wait_timeout_while(released, Duration::from_secs(10), |done| !*done)
            .map_err(|_| FileError::Unavailable)?;
        if *released { Ok(()) } else { Err(FileError::Unavailable) }
    }
    fn release(&self) {
        *self.released.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
        self.changed.notify_all();
    }
}
struct ReleaseOnDrop(Arc<EffectBlock>);
impl Drop for ReleaseOnDrop { fn drop(&mut self) { self.0.release(); } }

struct AdmissionAuthorization {
    current: Arc<authorization::RealAuthorization>,
    block: Arc<EffectBlock>,
}
impl LocalFileAuthorizationPort for AdmissionAuthorization {
    fn authorize(&self, actor: &TrustedFileActor, target: &FileAuthorizationTarget, action: ServerFileAction)
        -> Result<FileAuthorizationStamp, FileError> { self.current.authorize(actor, target, action) }
    fn action_snapshot(&self, actor: &TrustedFileActor) -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> {
        self.current.action_snapshot(actor)
    }
    fn fenced_effect(&self, actor: &TrustedFileActor,
        checks: &[(FileAuthorizationTarget, ServerFileAction, FileAuthorizationStamp)],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        // The accepted FIFO turn is paused before acquiring the real A1 fence.
        // No native callback or permissive authorization is substituted.
        self.block.before_original_fence()?;
        self.current.fenced_effect(actor, checks, effect)
    }
    fn fenced_root_change(&self, actor: &TrustedFileActor, published: bool,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.current.fenced_root_change(actor, published, effect)
    }
    fn fenced_directory_binding_reconciliation(&self, actor: &TrustedFileActor,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.current.fenced_directory_binding_reconciliation(actor, effect)
    }
    fn fenced_directory_publication_ack(&self, actor: &TrustedFileActor,
        ack: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>) -> Result<(), FileError> {
        self.current.fenced_directory_publication_ack(actor, ack)
    }
    fn fenced_directory_catalog(&self, actor: &TrustedFileActor,
        read: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>) -> Result<(), FileError> {
        self.current.fenced_directory_catalog(actor, read)
    }
}

struct NativeReceiptFailure(postgres::Client);
impl NativeReceiptFailure {
    fn install(fixture: &fixture::Fixture) -> Self {
        let mut sql = fixture.connect_file();
        sql.batch_execute("CREATE FUNCTION yichen_local_files.reject_admission_native_receipt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id='admission.unknown' AND NEW.state='applied' THEN RAISE EXCEPTION 'owned fixture rejects native receipt after actual mkdir'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_admission_native_receipt BEFORE UPDATE ON yichen_local_files.effects FOR EACH ROW EXECUTE FUNCTION yichen_local_files.reject_admission_native_receipt();").unwrap();
        Self(sql)
    }
}
impl Drop for NativeReceiptFailure {
    fn drop(&mut self) {
        if let Err(error) = self.0.batch_execute("DROP TRIGGER IF EXISTS reject_admission_native_receipt ON yichen_local_files.effects; DROP FUNCTION IF EXISTS yichen_local_files.reject_admission_native_receipt();") {
            eprintln!("owned admission native-receipt fixture cleanup failed: {error}");
        }
    }
}
fn stop(manager: Arc<LocalFileManager>) -> u128 {
    let lifecycle = manager.native_lifecycle(); let started = Instant::now(); lifecycle.request_stop();
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    assert!(lifecycle.actual_exit()); drop(manager);
    let deadline = Instant::now() + Duration::from_secs(3);
    while lifecycle.snapshot().is_some_and(|value| value.host_io_threads != 0 || value.host_supervisor_threads != 0) {
        assert!(Instant::now() < deadline, "owned admission host threads did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
    started.elapsed().as_micros()
}

#[test]
#[ignore = "T4-owned dedicated Ready bootstrap; natural initializer/test exit sealed before business"]
fn prepare_request_admission_owned_ready_fixture() {
    fixture::Fixture::prepare_request_admission();
}

#[test]
#[ignore = "T4-owned dedicated PG/normal worker; original namespace rejection, actual acceptance race and save ACK"]
fn owner_request_admission_keeps_original_namespace_receipts_and_later_fifo() {
    let fixture = fixture::Fixture::for_request_admission();
    let actor = owner(&fixture);
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("fixed normal worker"));
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(executable.parent().unwrap().join("file-worker-manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["build"]["protocol_version"], yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION);
    assert_eq!(manifest["build"]["worker_proof"], false);
    assert_eq!(manifest["build"]["read_diagnostics"], false);
    let block = Arc::new(EffectBlock::default());
    let authority = Arc::new(AdmissionAuthorization { current: fixture.authorization.clone(), block: block.clone() });
    let store = fixture.store();
    let manager = Arc::new(LocalFileManager::new_with_worker(store.clone(), authority,
        fixture.binding(), FileWorkerConfig::production(executable)).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    manager.configure_root(&actor, "admission.root", "root", &fixture.connected(), false, None, false).unwrap();
    let root = manager.enter_root(&actor, "root", 1000).unwrap();
    let small = manager.list(&actor, &LocalFileListRequest { directory_ref: root.entry_ref.clone(), cursor: None, page_size: 64 }, 1001)
        .unwrap().entries.into_iter().find(|entry| entry.display_name == "small").unwrap();
    let sequence_before = next_sequence(&fixture);
    let anchors_before = anchor_count(&fixture);

    let invalid = mkdir("admission.invalid", &root, "invalid/name");
    let (rejected, invalid_work) = yichen_file_worker::observe_worker_reads(|| manager.mutate_receipted(&actor, &invalid, 1002));
    let rejected = rejected.unwrap(); assert_rejected(&fixture, &rejected, "mutation");
    assert_eq!(invalid_work.ipc_requests, 0);
    assert_eq!(manager.lookup_effect(&actor, &invalid.operation_id).unwrap().unwrap(), rejected);
    let (same, same_work) = yichen_file_worker::observe_worker_reads(|| manager.mutate_receipted(&actor, &invalid, 1003));
    assert_eq!(same.unwrap(), rejected); assert_eq!(same_work.ipc_requests, 0);
    assert!(!original(&fixture, &invalid.operation_id)["effect"]["intent_json"].to_string().contains(&root.entry_ref));

    let invalid_binding = LocalFileDirectoryBindingRequest { operation_id: "admission.invalid.binding".into(),
        directory_ref: root.entry_ref.clone(), expected_revision: root.revision.clone(), display_name: "".into() };
    let (binding, binding_work) = yichen_file_worker::observe_worker_reads(||
        manager.register_directory_binding_receipted(&actor, &invalid_binding, 1004));
    let binding = binding.unwrap(); assert_rejected(&fixture, &binding.effect, "directory_binding");
    assert_eq!(binding.catalog_state, LocalFileDirectoryCatalogState::Pending); assert!(binding.target.is_none());
    assert_eq!(binding_work.ipc_requests, 0);
    assert_eq!(manager.lookup_directory_binding(&actor, &invalid_binding.operation_id).unwrap().unwrap(), binding);
    let (same_binding, same_binding_work) = yichen_file_worker::observe_worker_reads(||
        manager.register_directory_binding_receipted(&actor, &invalid_binding, 1005));
    assert_eq!(same_binding.unwrap(), binding); assert_eq!(same_binding_work.ipc_requests, 0);
    assert_eq!(next_sequence(&fixture), sequence_before); assert_eq!(anchor_count(&fixture), anchors_before);
    fixture.phase("two-real-owner-rejections-no-queue-or-native");

    let accepted = mkdir(ACCEPTED_OPERATION, &root, "accepted");
    let entered = block.arm(); let release_on_failure = ReleaseOnDrop(block.clone());
    let first_manager = manager.clone(); let first_actor = actor.clone(); let first_request = accepted.clone();
    let first = std::thread::spawn(move || first_manager.mutate_receipted(&first_actor, &first_request, 1006));
    entered.recv_timeout(Duration::from_secs(5)).expect("original accepted FIFO turn reached its real fence");
    let accepted_before = original(&fixture, ACCEPTED_OPERATION);
    assert_eq!(accepted_before["effect"]["state"], "prepared");
    assert!(accepted_before["effect"]["receipt_json"].is_null());
    assert_eq!(accepted_before["queue"]["state"], "running");
    let accepted_sequence = accepted_before["queue"]["sequence"].as_u64().unwrap();
    // Same request digest, but the second request-local lease is definitely
    // expired. Its prospective refusal must lose to the accepted original row.
    let (raced, race_work) = yichen_file_worker::observe_worker_reads(|| manager.mutate_receipted(&actor, &accepted, u64::MAX));
    let raced = raced.unwrap(); assert_eq!(raced.state, LocalFileEffectState::Prepared);
    assert_eq!(raced.accepted_sequence, Some(accepted_sequence)); assert!(raced.failure.is_none());
    assert_eq!(race_work.ipc_requests, 0); assert_eq!(original(&fixture, ACCEPTED_OPERATION), accepted_before);
    assert!(!fixture.files.join("accepted").exists());
    block.release(); drop(release_on_failure);
    let applied = first.join().unwrap().unwrap(); assert_eq!(applied.state, LocalFileEffectState::Applied);
    assert_eq!(applied.accepted_sequence, Some(accepted_sequence)); assert!(fixture.files.join("accepted").is_dir());
    let applied_before = original(&fixture, ACCEPTED_OPERATION);
    let conflicting = mkdir(ACCEPTED_OPERATION, &root, "different/name");
    let (conflict, conflict_work) = yichen_file_worker::observe_worker_reads(|| manager.mutate_receipted(&actor, &conflicting, 1007));
    assert_eq!(conflict, Err(FileError::Conflict)); assert_eq!(conflict_work.ipc_requests, 0);
    assert_eq!(original(&fixture, ACCEPTED_OPERATION), applied_before);
    fixture.phase("actual-accepted-race-and-digest-conflict-preserve-original");

    let fresh_root = manager.enter_root(&actor, "root", 1010).unwrap();
    let unknown_request = mkdir(UNKNOWN_OPERATION, &fresh_root, "unknown");
    let receipt_failure = NativeReceiptFailure::install(&fixture);
    assert_eq!(manager.mutate_receipted(&actor, &unknown_request, 1011), Err(FileError::EffectUncertain));
    assert!(fixture.files.join("unknown").is_dir());
    let unknown = manager.lookup_effect(&actor, UNKNOWN_OPERATION).unwrap().unwrap();
    assert_eq!(unknown.state, LocalFileEffectState::ReconcileRequired);
    assert!(unknown.accepted_sequence.unwrap() > accepted_sequence);
    let unknown_before = original(&fixture, UNKNOWN_OPERATION);
    assert_eq!(unknown_before["queue"]["state"], "finished");
    assert!(!unknown_before["effect"]["evidence_json"].is_null());
    let (same_unknown, unknown_work) = yichen_file_worker::observe_worker_reads(||
        manager.mutate_receipted(&actor, &unknown_request, u64::MAX));
    assert_eq!(same_unknown.unwrap(), unknown); assert_eq!(unknown_work.ipc_requests, 0);
    assert_eq!(original(&fixture, UNKNOWN_OPERATION), unknown_before);
    drop(receipt_failure);
    fixture.phase("native-unknown-keeps-original-evidence-without-replay");

    let lost_ack_request = mkdir("admission.lost.ack", &fresh_root, "lost/ack");
    let actor_binding = applied_before["effect"]["actor_binding"].as_str().unwrap();
    let lost_ack = store.proof_request_admission_lost_ack_once(actor_binding, &lost_ack_request.operation_id).unwrap();
    let sequence_before_ack = next_sequence(&fixture);
    let (uncertain, ack_work) = yichen_file_worker::observe_worker_reads(||
        manager.mutate_receipted(&actor, &lost_ack_request, 1012));
    assert_eq!(uncertain, Err(FileError::IntakeUncertain)); assert!(lost_ack.fired());
    assert_eq!(ack_work.ipc_requests, 0); assert_eq!(next_sequence(&fixture), sequence_before_ack);
    let recovered = manager.lookup_effect(&actor, &lost_ack_request.operation_id).unwrap().unwrap();
    assert_rejected(&fixture, &recovered, "mutation");
    let recovered_before = original(&fixture, &lost_ack_request.operation_id);
    let (same_ack, same_ack_work) = yichen_file_worker::observe_worker_reads(||
        manager.mutate_receipted(&actor, &lost_ack_request, 1013));
    assert_eq!(same_ack.unwrap(), recovered); assert_eq!(same_ack_work.ipc_requests, 0);
    assert_eq!(original(&fixture, &lost_ack_request.operation_id), recovered_before);
    fixture.phase("confirmed-commit-lost-ack-recovers-only-original-receipt");

    let healthy_root = manager.enter_root(&actor, "root", 1020).unwrap();
    let healthy = manager.mutate_receipted(&actor, &mkdir("admission.after", &healthy_root, "after"), 1021).unwrap();
    assert_eq!(healthy.state, LocalFileEffectState::Applied);
    assert!(healthy.accepted_sequence.unwrap() > unknown.accepted_sequence.unwrap());
    assert!(fixture.files.join("after").is_dir());
    assert!(!manager.list(&actor, &LocalFileListRequest { directory_ref: small.entry_ref, cursor: None, page_size: 64 }, 1022)
        .unwrap().entries.is_empty());
    let unfinished: i64 = fixture.connect_file().query_one(
        "SELECT COUNT(*) FROM yichen_local_files.effect_queue WHERE state<>'finished'", &[]).unwrap().get(0);
    assert_eq!(unfinished, 0); fixture.phase("later-legal-fifo-and-unrelated-read-complete");
    let exit_us = stop(manager);
    fs::write(fixture.root.join("request-admission-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "invalid_mutation": rejected, "invalid_binding": binding, "accepted_race": raced,
        "accepted_terminal": applied, "native_unknown": unknown, "after_commit_save_ack_lost": lost_ack.fired(),
        "save_ack_recovered_original": recovered, "later_legal": healthy,
        "unaccepted_rejections_keep_sequence_counter": true, "native_unknown_replay_ipc": unknown_work.ipc_requests,
        "race_second_request_ipc": race_work.ipc_requests, "unfinished_queue": unfinished, "actual_exit_us": exit_us
    })).unwrap()).unwrap();
}
