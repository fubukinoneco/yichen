// Real Windows picker-registry admission and normal file owner, not dialog UI.
use super::*;
use super::super::super::{file_transfer_client as clients, workspace_transfer_commands as commands};
use yichen_contracts::{LocalFileEntryView, WorkspaceTransferDownloadRequest, WorkspaceTransferUploadRequest};
use super::super::super::transfer_host_runtime::FileConsumerTestGate;

mod support;
mod preflight;
mod setup;
mod initial_ticket;
mod upload;
mod download;
mod location;
mod retirement;
use support::*;

const ROOT_ID: &str = "canonical-consumer-files";
const CHUNK: usize = 65_536;

struct Inputs { upload: String, download: String, healthy: String, manual: String, expired: String, after_expiry: String, location: String }
impl Inputs {
    fn new() -> Self {
        let inputs = Self { upload: ipc::random_hex(16).unwrap(), download: ipc::random_hex(16).unwrap(),
            healthy: ipc::random_hex(16).unwrap(), manual: ipc::random_hex(16).unwrap(),
            expired: ipc::random_hex(16).unwrap(), after_expiry: ipc::random_hex(16).unwrap(), location: ipc::random_hex(16).unwrap() };
        preflight::validate(&inputs);
        inputs
    }
}

struct Budget { started: Instant }
impl Budget {
    fn new() -> Self { Self { started: Instant::now() } }
    fn limit(&self, requested: Duration) -> Duration {
        Duration::from_secs(140).checked_sub(self.started.elapsed())
            .expect("file consumer exhausted its declared total budget").min(requested)
    }
    fn stage(&self, name: &str) {
        println!("T3 file consumer stage={name} utc_unix_ms={} elapsed_ms={} budget_ms=140000",
            ipc::unix_time_ms().unwrap(), self.started.elapsed().as_millis());
        assert!(self.started.elapsed() < Duration::from_secs(140), "file consumer exceeded its declared total budget");
    }
}

fn download_request(known: &KnownWorkspaceConnection, entry: &LocalFileEntryView,
    destination: &str, operation: &str, name: &str, total: usize) -> WorkspaceTransferDownloadRequest {
    WorkspaceTransferDownloadRequest { workspace_id: known.workspace_id.clone(), entry_ref: entry.entry_ref.clone(),
        expected_revision: entry.revision.clone(), expected_total_bytes: total as u64,
        destination_item_ref: destination.into(), destination_choice: None, name: name.into(), operation_id: operation.into() }
}

#[test]
fn real_file_consumer_static_inputs_use_original_picker_and_transfer_contracts() { Inputs::new(); }

#[test]
#[ignore = "owned Windows Wry/PG/account/TLS and normal6; real registry admission, not OS dialog; two bounded response deadlines, no OS fault/stress/SMB"]
fn real_picker_canonical_bytes_resume_and_offline_receiver_retirement() {
    let inputs = Inputs::new();
    let registrations = RegistrationInputs::new();
    let (workspace, runtime, program) = file_projection_fixture::preflight();
    let manifest: Value = serde_json::from_slice(&fs::read(program.join("runtime/file-worker/file-worker-manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["build"]["protocol_version"], yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION, "normal runtime must match this compiled file fixture");
    let approved = workspace.join(".validation/transfer-host-20261008");
    fs::create_dir_all(&approved).unwrap();
    let root = approved.join(format!("file-consumer-{}", ipc::random_hex(16).unwrap()));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    assert_eq!(root.parent(), Some(approved.canonicalize().unwrap().as_path()));
    let budget = Budget::new();
    println!("T3 actual file fixture owned_root={} process_id={} bootstrap_target_ms=40000 bootstrap_diagnostic_ms=45000 intentional_network_wait_ms=20000 recovery_target_ms=30000 cleanup_target_ms=20000 total_budget_ms=140000", root.display(), std::process::id());
    budget.stage("native_bootstrap");
    let mut host = NativeApp::with_file_worker(&root.join("host-data"), &runtime, "file-consumer-host", "a", &program);
    let mut member = NativeApp::with_file_worker(&root.join("member-data"), &runtime, "file-consumer-member", "b", &program);
    let (initialized, context) = start_host(&host, &root);
    let owner = TrustedLocalOwnerContext::from_trusted_host(initialized.workspace.workspace_id.clone(),
        host.scope.native.owner_person_id.clone(), host.scope.native.device_id.clone()).unwrap();
    let authorization = PostgresServerAuthorizationStore::new(host.app.state::<DesktopPostgresState>()
        .connect_primary_server_database(&host.app.state::<DesktopIdentityState>()).unwrap(),
        ServerAuthorizationCatalog::new(vec![], vec![]).unwrap());
    authorization.initialize(&owner, &ipc::random_hex(16).unwrap(), &ipc::random_hex(16).unwrap(), ipc::unix_time_ms().unwrap()).unwrap();
    let (mut known, _, _) = bootstrap::join_with_page(&host, &member, &initialized, &context, &registrations);
    install_client_context(&member, &root.join("member-data"), &mut known);
    let shared = setup::owned_drive_source::create_files(&workspace,
        &format!("file-consumer-{}", ipc::random_hex(16).unwrap()));
    fs::write(root.join("business-source.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "files": shared, "entry": "formal owner logical-drive discovery and directory registration", "same_volume_only": true
    })).unwrap()).unwrap();
    let member_id = known.member_card.as_ref().unwrap().claims.member_id.clone();
    let directory_target = setup::shared_root(&host, &member, &initialized, &authorization, &owner, &shared, &member_id);
    let parent = remote_root(&member, &mut known, &directory_target.directory_anchor);
    let selected_files = root.join("selected-source"); fs::create_dir(&selected_files).unwrap();
    let destinations = root.join("selected-destination"); fs::create_dir(&destinations).unwrap();
    let other_destination = root.join("other-destination"); fs::create_dir(&other_destination).unwrap();
    let bytes: Vec<_> = (0..CHUNK * 3 + 19).map(|index| (index.wrapping_mul(17) % 251) as u8).collect();
    let source_path = selected_files.join("source.bin"); fs::write(&source_path, &bytes).unwrap();
    let healthy_bytes = vec![0x69_u8; 16_403];
    let healthy_path = selected_files.join("healthy.bin"); fs::write(&healthy_path, &healthy_bytes).unwrap();
    let source_ref = select(&member, &source_path, false);
    let healthy_ref = select(&member, &healthy_path, false);
    let destination_ref = select(&member, &destinations, true);
    let other_destination_ref = select(&member, &other_destination, true);
    budget.stage("real_scope_picker_and_destination_prepared");
    let upload_request = WorkspaceTransferUploadRequest { workspace_id: known.workspace_id.clone(), picker_item_ref: source_ref,
        parent_ref: parent.entry_ref.clone(), name: "uploaded.bin".into(), operation_id: inputs.upload.clone() };
    let (uploaded, receipt_observed, receipt_utc) = upload::finish_before_first_send(
        &host, &member, &mut known, &context, &authorization, &owner, &upload_request, &shared, &bytes, &budget);
    let (entry, upload_release) = remote_file(&host, &member, &mut known, &context,
        &uploaded.task.identity, &parent.entry_ref, "uploaded.bin", (receipt_observed, receipt_utc), &budget);
    budget.stage("picker_upload_physical_receipt_completed");
    let healthy_request = WorkspaceTransferUploadRequest { workspace_id: known.workspace_id.clone(), picker_item_ref: healthy_ref,
        parent_ref: parent.entry_ref.clone(), name: "healthy.bin".into(), operation_id: inputs.healthy.clone() };
    let download_request = download_request(&known, &entry, &destination_ref, &inputs.download, "downloaded.bin", bytes.len());
    let downloaded = download::loss_resume_with_later_healthy_task(&host, &member, &mut known, &context,
        &download_request, &healthy_request, &destinations, &bytes, &healthy_bytes, &budget);
    assert_eq!(fs::read(shared.join("healthy.bin")).unwrap(), healthy_bytes);
    budget.stage("same_task_verified_resume_and_healthy_task_completed");
    download::same_operation_keeps_destination(&member, &download_request, &downloaded, &other_destination_ref, &budget);
    assert!(!other_destination.join("downloaded.bin").exists());
    let location = location::original_range_rejects_moved_directory(&host, &member, &mut known, &context,
        &shared, &parent, &destination_ref, &destinations, &inputs.location, &bytes, &budget);
    budget.stage("same_task_current_location_change_rejected");
    let manual_request = self::download_request(&known, &entry, &destination_ref, &inputs.manual, "manually-paused.bin", bytes.len());
    download::manual_pause_is_not_network_recovery(&host, &member, &mut known, &context, &manual_request, &budget);
    budget.stage("manual_pause_preserved");
    let expired_request = self::download_request(&known, &entry, &destination_ref, &inputs.expired, "expired.bin", bytes.len());
    let retirement = retirement::offline_exact_stage_after_real_network_deadline(&host, &member, &mut known, &context,
        &expired_request, &destinations, &shared, &source_path, &bytes, &budget);
    budget.stage("offline_original_stage_retired");
    connect_projection(&member, &mut known);
    let next = WorkspaceTransferUploadRequest { name: "after-expiry.bin".into(), operation_id: inputs.after_expiry.clone(), ..healthy_request };
    let continued = upload(&member, &next);
    assert_completed(&member, &continued.task.identity, &healthy_bytes, &budget);
    assert_eq!(fs::read(shared.join("after-expiry.bin")).unwrap(), healthy_bytes);
    assert_eq!(fs::read(&source_path).unwrap(), bytes);
    assert_eq!(fs::read(destinations.join("downloaded.bin")).unwrap(), bytes);
    budget.stage("healthy_queue_continues_after_retirement");
    let result = json!({ "picker": "actual native registry admission, no OS dialog",
        "upload": uploaded, "upload_release": upload_release, "download": downloaded, "location": location, "retirement": retirement,
        "later_task": continued.task.identity, "source_sha256": hex(&Sha256::digest(&bytes)),
        "normal_protocol": 6, "clock": "local receiver and exact canonical maintenance only; authorization uses real UTC" });
    drop(authorization);
    drop(context);
    member.finish();
    host.finish();
    budget.stage("all_actual_workers_and_owned_postgres_returned");
    fs::write(root.join("file-consumer-results.json"), serde_json::to_vec_pretty(&result).unwrap()).unwrap();
}
