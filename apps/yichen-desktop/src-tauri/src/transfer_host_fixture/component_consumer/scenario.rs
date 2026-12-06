use super::*;
use yichen_transfer::{CanonicalTransferPurpose, CanonicalTransferTask};

struct PausedUpload<T> {
    entered: mpsc::Receiver<()>,
    release: Option<mpsc::Sender<()>>,
    worker: Option<
        std::thread::JoinHandle<
            Result<T, yichen_interconnect::client::ClientError>,
        >,
    >,
}

impl<T: Send + 'static> PausedUpload<T> {
    fn start(
        context: &Arc<ServerHostContext>,
        work: impl FnOnce() -> Result<T, yichen_interconnect::client::ClientError> + Send + 'static,
    ) -> Self {
        let (entered, observed) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        context
            .transfer_runtime
            .get()
            .unwrap()
            .as_ref()
            .unwrap()
            .set_verify_commit_barrier(Arc::new(VerifyCommitTestBarrier {
                entered,
                release: Mutex::new(wait),
            }));
        Self {
            entered: observed,
            release: Some(release),
            worker: Some(std::thread::spawn(work)),
        }
    }

    fn await_original_finish(&self) {
        self.entered
            .recv_timeout(Duration::from_secs(25))
            .expect("the genuine original Finish worker must reach its owned fixture barrier");
    }

    fn complete(
        mut self,
    ) -> Result<T, yichen_interconnect::client::ClientError> {
        self.release.take().unwrap().send(()).unwrap();
        self.worker
            .take()
            .unwrap()
            .join()
            .expect("the original thin native consumer must return")
    }
}

impl<T> Drop for PausedUpload<T> {
    fn drop(&mut self) {
        // Release before joining, including when a real contract assertion fails.
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn stage(started: Instant, name: &str) {
    println!(
        "small_component_stage={name} unix_ms={} elapsed_ms={} total_budget_ms=150000",
        ipc::unix_time_ms().unwrap(),
        started.elapsed().as_millis()
    );
    assert!(
        started.elapsed() < Duration::from_secs(150),
        "owned small fixture exceeded its declared budget"
    );
}

fn original_component_task(
    tasks: Vec<CanonicalTransferTask>,
    facts: &ComponentFacts,
    asset: &str,
) -> CanonicalTransferTask {
    let mut matching = tasks.into_iter().filter(|task| {
        matches!(&task.purpose, Some(CanonicalTransferPurpose::ComponentAssetUpload(binding))
            if binding.originating_instance_id == facts.instance_id && binding.component_id == facts.component_id
                && binding.asset_id == asset)
    });
    let original = matching
        .next()
        .expect("the actual canonical admission must contain its original typed purpose");
    assert!(
        matching.next().is_none(),
        "one original selected asset must not create another canonical task"
    );
    original
}

fn assert_live_quota(host: &NativeApp, member: &str, expected: usize) {
    let service = host
        .app
        .state::<DesktopComponentState>()
        .remote_instance_service();
    let actual = service
        .fixture_live_member_instances(member, COMPONENT)
        .unwrap();
    assert_eq!(
        actual, expected,
        "the original Host manager, not local display slots, must release the old member quota"
    );
}

pub(super) fn run() {
    let inputs = setup::preflight();
    let started = Instant::now();
    let registration = RegistrationInputs::new();
    let mut host = NativeApp::with_file_worker(
        &inputs.root.join("host-data"),
        &inputs.runtime,
        "small-consumer-host",
        "a",
        &inputs.program,
    );
    setup::install_original_component_ports(&host, &inputs.root.join("host-data"), &inputs.program);
    let local_instance = setup::native_instance(&host);
    let local_bytes = b"unchanged original owner personal data";
    setup::native_write(&host, &local_instance, None, local_bytes);
    let mut issuer = NativeApp::with_file_worker(
        &inputs.root.join("member-data"),
        &inputs.runtime,
        "small-consumer-member",
        "b",
        &inputs.program,
    );
    let (initialized, context) = start_host(&host, &inputs.root);
    let (authorization, owner, version) =
        setup::publish_original_component(&host, &initialized, &context);
    let (known, _, _) =
        bootstrap::join_with_page(&host, &issuer, &initialized, &context, &registration);
    let member_id = known.member_card.as_ref().unwrap().claims.member_id.clone();
    setup::grant_original_member_use(&authorization, &owner, &member_id);
    let mut client = setup::import_original_client(&issuer, &inputs.root);
    let invitation = yichen_interconnect::encode_invitation_code(
        &yichen_contracts::WorkspaceInvitation::Server {
            server_license: initialized.license.clone(),
        },
    )
    .unwrap();
    assert_eq!(
        setup::connect_original_client(
            &client,
            &invitation,
            registration.password_authentication()
        ),
        known.workspace_id
    );
    client.start_maintenance();
    let consumer = Arc::new(OwnedComponentConsumer::open(
        client.client.clone(),
        &client.selected(&known.workspace_id),
        &inputs.root,
        &inputs.catalog,
        COMPONENT,
        &version,
        yichen_file_worker::FileWorkerConfig::production_from_program_root(&inputs.program)
            .unwrap(),
    )
    .unwrap());
    let original_display = consumer.facts().unwrap();
    let support = consumer.tool_support().unwrap();
    assert_eq!(support["component_id"], COMPONENT);
    assert_eq!(support["ready"], true);
    let writer = Arc::clone(&consumer);
    let paused_userdata = PausedUpload::start(&context, move ||
        writer.user_data_write("owned-userdata-write", USERDATA_PATH, USERDATA_BYTES));
    paused_userdata.await_original_finish();
    let journal = host.app.state::<DesktopPostgresState>()
        .transfers_for_workspace(host.scope.profile.workspace_database_key()).unwrap();
    let mut userdata = journal.shared_canonical_tasks(&known.workspace_id, 0, 128).unwrap().into_iter().filter(|task|
        matches!(&task.purpose, Some(CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(binding))
            if binding.originating_instance_id == original_display.instance_id && binding.relative_path == USERDATA_PATH));
    let original_userdata = userdata.next().expect("the original userdata upload is admitted once");
    assert!(userdata.next().is_none());
    assert_eq!(original_userdata.progress.state, UnifiedTransferState::Committing);
    let pending = client.client.transfer_query(&client.selected(&known.workspace_id), WorkspaceTransferTaskRequest {
        workspace_id: known.workspace_id.clone(), identity: original_userdata.descriptor.identity.clone() }).unwrap();
    assert_eq!(pending.task.state, UnifiedTransferState::Committing,
        "Query returns before the held genuine sink is released; it cannot cold-open or wait for Finish");
    assert!(pending.receipt.is_none());
    let written = paused_userdata.complete().unwrap();
    assert_eq!(written["applied"], true);
    assert_eq!(
        consumer.user_data_read(USERDATA_PATH).unwrap()["bytes"],
        json!(USERDATA_BYTES)
    );
    let selector = NativeMemberComponentProjectionSelector {
        workspace_id: known.workspace_id.clone(),
        member_id: member_id.clone(),
        object: None,
    };
    assert_eq!(
        setup::native_read(&host, &local_instance, Some(selector.clone())).unwrap(),
        USERDATA_BYTES
    );
    assert_eq!(
        setup::native_read(&host, &local_instance, None).unwrap(),
        local_bytes
    );
    let applied_userdata = journal.canonical_task(&original_userdata.descriptor.identity).unwrap().unwrap();
    assert_eq!(applied_userdata.userdata_finalization.as_ref().unwrap().phase,
        yichen_transfer::ComponentUserDataFinalizationPhase::Applied);
    assert!(applied_userdata.actor == yichen_contracts::TransferActor::ServerMember {
        member_id: member_id.clone(), device_id: client.device.clone()
    }, "the strict cold reader must retain the original thin uploader actor");
    // The imported thin client is a distinct device, not the issuer's session.
    let session_id: String = {
        let postgres = host.app.state::<DesktopPostgresState>();
        let identity = host.app.state::<DesktopIdentityState>();
        let mut observer = postgres.connect_primary_server_database(&identity).unwrap();
        let now = i64::try_from(ipc::unix_time_ms().unwrap()).unwrap();
        observer.query_one("SELECT session_id FROM yichen_server.short_sessions
            WHERE workspace_id=$1 AND server_id=$2 AND member_id=$3 AND person_id=$4
              AND device_id=$5 AND state='active' AND idle_expires_at_unix_ms>$6
              AND expires_at_unix_ms>$6 ORDER BY created_at_unix_ms DESC LIMIT 1",
            &[&known.workspace_id, &context.license.claims.server_id, &member_id,
              &client.person, &client.device, &now]).unwrap().get(0)
    };
    let (session, _) = context.session_store.refresh_current_session(&session_id).unwrap();
    assert!(session.workspace_id == known.workspace_id
        && session.server_id == context.license.claims.server_id
        && session.member_id == member_id && session.person_id == client.person
        && session.device_id == client.device,
        "the actual current thin session must match all original source and actor facts");
    context.transfer_runtime.get().unwrap().as_ref().unwrap()
        .fixture_verify_applied_userdata_cold_source(&session, &original_userdata.descriptor.identity).unwrap();
    assert_live_quota(&host, &member_id, 1);
    stage(
        started,
        "actual_member_tool_consumed_original_host_userdata",
    );

    let source_path = inputs.root.join("small-input.bin");
    let bytes = synthetic_bytes(UPLOAD_BYTES);
    fs::write(&source_path, &bytes).unwrap();
    let work = consumer
        .select_asset_work("owned-upload", "owned-small-input", &source_path)
        .unwrap();
    let paused = PausedUpload::start(&context, move || work.run());
    paused.await_original_finish();
    let journal = host
        .app
        .state::<DesktopPostgresState>()
        .transfers_for_workspace(host.scope.profile.workspace_database_key())
        .unwrap();
    let original = original_component_task(
        journal
            .shared_canonical_tasks(&known.workspace_id, 0, 128)
            .unwrap(),
        &original_display,
        "owned-small-input",
    );
    assert_eq!(original.progress.verified_bytes, UPLOAD_BYTES as u64);
    assert_eq!(original.descriptor.total_bytes, UPLOAD_BYTES as u64);
    assert!(
        original.receipt.is_none(),
        "the barrier must precede real receipt publication and Workbench freezing"
    );
    consumer.retire_display().unwrap();
    assert_eq!(
        consumer.user_data_read(USERDATA_PATH).err().unwrap().code(),
        "remote.request_context_changed"
    );
    assert_eq!(
        consumer
            .task_submit("owned-closed-task", json!({}))
            .err()
            .unwrap()
            .code(),
        "remote.request_context_changed",
        "a closed display must not admit new Workbench work"
    );
    assert_eq!(
        consumer
            .select_asset_work(
                "owned-closed-upload",
                "owned-must-not-enqueue",
                &source_path
            )
            .err()
            .unwrap()
            .code(),
        "remote.request_context_changed",
        "a closed display must not admit another canonical upload"
    );
    assert_live_quota(&host, &member_id, 0);
    let new_display = consumer
        .reopen(&client.selected(&known.workspace_id))
        .unwrap();
    assert_ne!(new_display.instance_id, original_display.instance_id);
    assert_live_quota(&host, &member_id, 1);
    assert_eq!(
        consumer.user_data_read(USERDATA_PATH).unwrap()["bytes"],
        json!(USERDATA_BYTES)
    );
    let frozen = paused.complete().expect(
        "already admitted original Finish and byte freezing survive display-only retirement",
    );
    assert_eq!(frozen.asset_id, "owned-small-input");
    assert_eq!(frozen.handle.sha256, hex(&Sha256::digest(&bytes)));
    assert_eq!(frozen.handle.size_bytes, UPLOAD_BYTES as u64);
    let completed = journal
        .canonical_task(&original.descriptor.identity)
        .unwrap()
        .unwrap();
    assert_eq!(completed.descriptor, original.descriptor);
    assert_eq!(completed.purpose, original.purpose);
    assert_eq!(completed.progress.state, UnifiedTransferState::Completed);
    let receipt = completed
        .receipt
        .clone()
        .expect("actual physical Host receipt is mandatory");
    assert_eq!(receipt.sha256, frozen.handle.sha256);
    assert_eq!(receipt.size_bytes, frozen.handle.size_bytes);
    assert_eq!(
        receipt.actor,
        yichen_contracts::TransferActor::ServerMember {
            member_id: member_id.clone(),
            device_id: client.device.clone()
        }
    );
    assert_eq!(
        journal
            .shared_canonical_tasks(&known.workspace_id, 0, 128)
            .unwrap()
            .into_iter()
            .filter(|task| {
                matches!(
                    &task.purpose,
                    Some(CanonicalTransferPurpose::ComponentAssetUpload(_))
                )
            })
            .count(),
        1,
        "display retirement and finalization cannot re-enqueue the completed original transfer"
    );
    stage(
        started,
        "old_original_finish_receipt_and_actual_freezing_after_new_display",
    );

    consumer.retire_display().unwrap();
    assert_live_quota(&host, &member_id, 0);
    drop(consumer);
    client.restart(
        "small-consumer-member isolated formal identity passphrase",
        &known.workspace_id,
    );
    let consumer = OwnedComponentConsumer::open(
        client.client.clone(),
        &client.selected(&known.workspace_id),
        &inputs.root,
        &inputs.catalog,
        COMPONENT,
        &version,
        yichen_file_worker::FileWorkerConfig::production_from_program_root(&inputs.program)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        consumer.user_data_read(USERDATA_PATH).unwrap()["bytes"],
        json!(USERDATA_BYTES)
    );
    let recovered = client
        .client
        .transfer_query(
            &client.selected(&known.workspace_id),
            WorkspaceTransferTaskRequest {
                workspace_id: known.workspace_id.clone(),
                identity: original.descriptor.identity.clone(),
            },
        )
        .unwrap();
    assert_eq!(recovered.task.identity, original.descriptor.identity);
    assert_eq!(recovered.task.state, UnifiedTransferState::Completed);
    assert_eq!(
        journal
            .shared_canonical_tasks(&known.workspace_id, 0, 128)
            .unwrap()
            .into_iter()
            .filter(|task| {
                matches!(
                    &task.purpose,
                    Some(CanonicalTransferPurpose::ComponentAssetUpload(_))
                )
            })
            .count(),
        1,
        "native restart only queries the original canonical task; it does not resubmit it"
    );
    stage(
        started,
        "native_restart_reads_persistent_member_result_and_original_transfer",
    );

    let revoked_display = consumer.facts().unwrap();
    let revoked_bytes = synthetic_bytes(REVOKED_UPLOAD_BYTES);
    let revoked_path = inputs.root.join("revoked-small-input.bin");
    fs::write(&revoked_path, &revoked_bytes).unwrap();
    let work = consumer.select_asset_work("owned-revoked-upload", "owned-revoked-input", &revoked_path).unwrap();
    let paused = PausedUpload::start(&context, move || work.run());
    paused.await_original_finish();
    let revoked_original = original_component_task(
        journal
            .shared_canonical_tasks(&known.workspace_id, 0, 128)
            .unwrap(),
        &revoked_display,
        "owned-revoked-input",
    );
    consumer.retire_display().unwrap();
    assert_live_quota(&host, &member_id, 0);
    client
        .client
        .logout_account(&client.selected(&known.workspace_id))
        .expect("actual original TLS account logout revokes the captured source session");
    assert!(
        paused.complete().is_err(),
        "real captured session revocation is not display-only retirement"
    );
    host.app
        .state::<DesktopInterconnectState>()
        .drain_owned_source_work(Duration::from_secs(15))
        .unwrap();
    let revoked = journal
        .canonical_task(&revoked_original.descriptor.identity)
        .unwrap()
        .unwrap();
    assert_eq!(revoked.descriptor, revoked_original.descriptor);
    assert_eq!(revoked.progress.state, UnifiedTransferState::Revoked);
    assert!(revoked.receipt.is_none() && revoked.receiver_acceptance.is_none());
    assert_eq!(
        journal
            .shared_canonical_tasks(&known.workspace_id, 0, 128)
            .unwrap()
            .into_iter()
            .filter(|task| {
                matches!(
                    &task.purpose,
                    Some(CanonicalTransferPurpose::ComponentAssetUpload(_))
                )
            })
            .count(),
        2,
        "revocation cannot turn an uncertain original upload into another operation"
    );
    consumer.retire_display().unwrap();
    drop(consumer);
    client.finish();
    stage(
        started,
        "actual_session_revoke_denies_original_finish_without_redispatch",
    );

    let managed_bytes =
        b"original local owner can manage ordinary member results while remote is offline";
    setup::native_write(
        &host,
        &local_instance,
        Some(selector.clone()),
        managed_bytes,
    );
    assert_eq!(
        setup::native_read(&host, &local_instance, Some(selector)).unwrap(),
        managed_bytes
    );
    assert_eq!(
        setup::native_read(&host, &local_instance, None).unwrap(),
        local_bytes
    );
    assert_eq!(fs::read(&source_path).unwrap(), bytes);
    assert_eq!(fs::read(&revoked_path).unwrap(), revoked_bytes);
    let result = json!({"scope":"small native consumer; no UI, OS dialog, model or bulk claim",
        "userdata_bytes":USERDATA_BYTES.len(),"upload_bytes":UPLOAD_BYTES,"revoked_upload_bytes":REVOKED_UPLOAD_BYTES,
        "original_display":original_display,"new_display":new_display,"original_transfer":original.descriptor.identity,
        "receipt":receipt,"frozen_binding":frozen,"restart_task":recovered.task,
        "revoked_original_transfer":revoked.descriptor.identity,"revoked_state":revoked.progress.state,
        "task_admission":"pending original restricted native sidecar and approved provider setup; not executed",
        "unknown_finish_recovery":"not injected by this test; no claim",
        "stage_expiry_12h":"not executed by this test; no claim",
        "retirement_boundary":"all small upload bytes already verified; original Finish/readback/commit/freezing still pending"});
    drop(journal);
    drop(authorization);
    drop(context);
    issuer.finish();
    host.finish();
    stage(started, "all_owned_native_workers_and_postgres_returned");
    fs::write(
        inputs.root.join("small-consumer-results.json"),
        serde_json::to_vec_pretty(&result).unwrap(),
    )
    .unwrap();
}

/// Only T4/root may call this after an original native restricted-sidecar
/// AdmissionStatus probe and provider setup. This function never supplies a fake
/// accepted ref, task completion, callback, channel or provider.
pub(super) fn admit_original_task_and_prove_actual_pin(
    host: &NativeApp,
    consumer: &OwnedComponentConsumer,
    binding: &LlmToolboxAssetBinding,
    caller_key: &str,
) -> Value {
    let before = consumer.task_admission_status(caller_key).unwrap();
    assert_eq!(before["schema_version"], "2.0");
    assert_eq!(before["operation"], "llm.task.admission-status.result");
    assert_eq!(before["caller_idempotency_key"], caller_key);
    assert_eq!(
        before["task_port_ref"],
        "port:llm-workbench-remote-component-v2"
    );
    assert_eq!(
        before["state"], "not_found",
        "this helper is only for a freshly allocated first intent; current/historical/unknown are queried, never resubmitted"
    );
    let submitted = consumer.task_submit("owned-real-task-submit", json!({
        "task_type_id":"yichen.entry_wordbook.answer", "caller_idempotency_key":caller_key,
        "goal":"Read the attached synthetic binary input and report only its size and SHA256. Do not access the browser, screen, native desktop or any external resource.",
        "acceptance_contract":{"summary":"Report the attached owned synthetic input size and SHA256 only.",
            "criteria":["Report only the supplied synthetic input size and SHA256."],
            "forbidden_outcomes":["Access an external resource, browser, screen or native desktop."]},
        "context":{}, "business_input":{}, "asset_bindings":[binding]
    })).unwrap();
    assert_eq!(submitted["schema_version"], "2.0");
    assert_eq!(submitted["operation"], "llm.task.submit.result");
    assert_eq!(submitted["admitted"], true);
    assert_eq!(submitted["disposition"], "admitted");
    assert_eq!(submitted["caller_idempotency_key"], caller_key);
    assert_eq!(submitted["task_port_ref"], before["task_port_ref"]);
    assert_eq!(submitted["execution_ref"], before["execution_ref"]);
    assert_eq!(submitted["lifecycle_state"], "queued");
    assert_eq!(submitted["retryable"], false);
    assert!(submitted["error"].is_null() && submitted["retry_after_unix_ms"].is_null());
    let execution_ref = submitted["execution_ref"]
        .as_str()
        .expect("an actual original sidecar execution ref is mandatory");
    let input = host
        .app
        .state::<crate::component_llm_workbench::DesktopComponentLlmWorkbenchState>()
        .resolve_input(
            execution_ref,
            &host
                .app
                .state::<crate::workbench_assets::DesktopWorkbenchAssetState>(),
            &format!("asset:{}", binding.handle.handle_id),
            crate::workbench_assets::ExpectedAssetMetadata {
                kind: "file",
                media_type: &binding.handle.mime_type,
                sha256: &binding.handle.sha256,
                size_bytes: binding.handle.size_bytes,
                display_name: Some(&binding.handle.display_name),
            },
        )
        .unwrap();
    let status = consumer.task_admission_status(caller_key).unwrap();
    assert_eq!(status["execution_ref"], submitted["execution_ref"]);
    json!({"submit":submitted,"original_input_pin":input,"same_key_status":status})
}
