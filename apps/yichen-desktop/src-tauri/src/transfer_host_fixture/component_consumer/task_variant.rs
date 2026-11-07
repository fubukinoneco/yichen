// Unregistered until T4 schedules the original provider/native Task stage.
use super::*;
use yichen_runtime::StopReason;

const TASK_PORT: &str = "port:llm-workbench-remote-component-v2";
const TASK_GATE: &str = "YICHEN_VALIDATION_COMPONENT_TASK_APPROVED";
const TASK_GATE_VALUE: &str = "original-owned-native-workflow";

struct OriginalTaskRuntime<'a> {
    host: &'a NativeApp,
    stopped: bool,
}

impl<'a> OriginalTaskRuntime<'a> {
    fn activate(host: &'a NativeApp, root: &Path, program: &Path) -> Result<Self, &'static str> {
        let layout = DataRootLayout::initialize(&program.join("yichen-desktop.exe"), Some(root))
            .map_err(|_| "owned_fixture.task_layout_not_ready")?;
        if !program.join("runtime/ocr-runtime").is_dir() {
            return Err("owned_fixture.task_ocr_runtime_not_ready");
        }
        assert!(
            host.app
                .manage(crate::mode::DesktopModeState::new(&layout)?)
        );
        assert!(
            host.app
                .manage(crate::browser_service::BrowserServiceHost::default())
        );
        let runtime = Self {
            host,
            stopped: false,
        };
        let workbench = host
            .app
            .state::<crate::llm_workbench::DesktopLlmWorkbenchState>();
        workbench.attach_browser_service(host.app.handle().clone())?;
        workbench.activate_person(&host.scope.native.owner_person_id)?;
        let ready = workbench
            .readiness(&host.scope.native.owner_person_id)
            .ok_or("owned_fixture.task_runtime_not_ready")?;
        if !ready.available || ready.person_id != host.scope.native.owner_person_id {
            return Err("owned_fixture.task_runtime_not_ready");
        }
        Ok(runtime)
    }

    fn restart_original_owner(&self) {
        let workbench = self
            .host
            .app
            .state::<crate::llm_workbench::DesktopLlmWorkbenchState>();
        workbench
            .deactivate(StopReason::ApplicationShutdown)
            .unwrap();
        workbench
            .activate_person(&self.host.scope.native.owner_person_id)
            .unwrap();
        assert!(
            workbench
                .readiness(&self.host.scope.native.owner_person_id)
                .unwrap()
                .available
        );
    }

    fn finish(mut self) {
        self.host
            .app
            .state::<crate::llm_workbench::DesktopLlmWorkbenchState>()
            .deactivate(StopReason::ApplicationShutdown)
            .unwrap();
        self.stopped = true;
        let ready = self
            .host
            .app
            .state::<crate::llm_workbench::DesktopLlmWorkbenchState>()
            .readiness(&self.host.scope.native.owner_person_id)
            .unwrap();
        assert!(!ready.available && ready.manager_instance_ref.is_empty());
    }
}

impl Drop for OriginalTaskRuntime<'_> {
    fn drop(&mut self) {
        if !self.stopped {
            if let Err(code) = self
                .host
                .app
                .state::<crate::llm_workbench::DesktopLlmWorkbenchState>()
                .deactivate(StopReason::ApplicationShutdown)
            {
                eprintln!("owned original Task runtime cleanup pending: {code}");
            }
        }
    }
}

fn quota(host: &NativeApp, member: &str, expected: usize) {
    assert_eq!(
        host.app
            .state::<DesktopComponentState>()
            .remote_instance_service()
            .fixture_live_member_instances(member, COMPONENT)
            .unwrap(),
        expected
    );
}

fn status(consumer: &OwnedComponentConsumer, key: &str, original_ref: Option<&str>) -> Value {
    let value = consumer.task_admission_status(key).unwrap();
    assert_eq!(value["schema_version"], "2.0");
    assert_eq!(value["operation"], "llm.task.admission-status.result");
    assert_eq!(value["task_port_ref"], TASK_PORT);
    assert_eq!(value["caller_idempotency_key"], key);
    assert!(
        value["execution_ref"]
            .as_str()
            .is_some_and(|reference| reference.starts_with("task:"))
    );
    if let Some(original_ref) = original_ref {
        assert_eq!(value["execution_ref"], original_ref);
    }
    value
}

fn actual_pin(host: &NativeApp, original_ref: &str, binding: &LlmToolboxAssetBinding) -> Value {
    let resolved = host
        .app
        .state::<crate::component_llm_workbench::DesktopComponentLlmWorkbenchState>()
        .resolve_input(
            original_ref,
            &host
                .app
                .state::<crate::workbench_assets::DesktopWorkbenchAssetState>(),
            &format!("asset:{}", binding.handle.handle_id),
            crate::workbench_assets::ExpectedAssetMetadata {
                kind: "file",
                media_type: &binding.handle.mime_type,
                size_bytes: binding.handle.size_bytes,
                sha256: &binding.handle.sha256,
                display_name: Some(&binding.handle.display_name),
            },
        )
        .expect("the accepted Task must still hold its input pin at this boundary; terminal-before-observation is inconclusive, not a close regression");
    assert_eq!(resolved["size_bytes"], binding.handle.size_bytes);
    assert_eq!(resolved["sha256"], binding.handle.sha256);
    // The original resolver has already verified the actual frozen file. Do
    // not export its private source path in a result packet or renderer DTO.
    json!({"public_ref":resolved["public_ref"],"size_bytes":resolved["size_bytes"],"sha256":resolved["sha256"]})
}

fn owned_text_input() -> (Vec<u8>, String, String) {
    let first = ipc::random_hex(16).unwrap();
    let last = ipc::random_hex(16).unwrap();
    let prefix = format!("FIRST_OWNED_TOKEN={first}\n");
    let suffix = format!("\nLAST_OWNED_TOKEN={last}\n");
    let mut bytes = prefix.into_bytes();
    bytes.resize(UPLOAD_BYTES - suffix.len(), b'x');
    bytes.extend_from_slice(suffix.as_bytes());
    assert_eq!(bytes.len(), UPLOAD_BYTES);
    (bytes, first, last)
}

fn discover_original(consumer: &OwnedComponentConsumer, key: &str, original_ref: &str) -> Value {
    let page = consumer.task_list(None).unwrap();
    assert_eq!(page["schema_version"], "2.0");
    assert_eq!(page["operation"], "llm.task.list.result");
    let admissions = page["admissions"]
        .as_array()
        .expect("the real restricted remote discovery route must be present");
    assert!(admissions.len() <= 25);
    let matching: Vec<_> = admissions
        .iter()
        .filter(|admission| {
            admission["caller_idempotency_key"] == key && admission["execution_ref"] == original_ref
        })
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "reopening or restarting must discover the original admission once, not submit it again"
    );
    page
}

fn wait_for_actual_terminal(consumer: &OwnedComponentConsumer, original_ref: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(240);
    loop {
        let value = consumer.task_get(original_ref).unwrap();
        assert_eq!(value["schema_version"], "2.0");
        assert_eq!(value["operation"], "llm.task.get.result");
        assert_eq!(value["execution_ref"], original_ref);
        if value["disposition"] == "final" {
            assert_eq!(value["task"]["execution_ref"], original_ref);
            assert_eq!(value["task"]["lifecycle_state"], "terminal");
            assert_eq!(value["task"]["terminal_disposition"], "completed");
            return value;
        }
        assert_eq!(
            value["disposition"], "active",
            "unknown/not_found is retained as the original intent; never resubmit it"
        );
        assert!(
            Instant::now() < deadline,
            "the actual provider workflow exceeded its declared 240-second terminal budget"
        );
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn run() -> Result<Value, &'static str> {
    if std::env::var(TASK_GATE).ok().as_deref() != Some(TASK_GATE_VALUE) {
        return Err("owned_fixture.original_provider_stage_not_scheduled");
    }
    let inputs = setup::preflight();
    let registration = RegistrationInputs::new();
    let mut host = NativeApp::with_file_worker(
        &inputs.root.join("host-data"),
        &inputs.runtime,
        "small-consumer-host",
        "a",
        &inputs.program,
    );
    setup::install_original_component_ports(&host, &inputs.root.join("host-data"), &inputs.program);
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
    let member = known.member_card.as_ref().unwrap().claims.member_id.clone();
    setup::grant_original_member_use(&authorization, &owner, &member);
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
    let runtime = match OriginalTaskRuntime::activate(
        &host,
        &inputs.root.join("host-data"),
        &inputs.program,
    ) {
        Ok(runtime) => runtime,
        Err(code) => {
            let pending = json!({"status":"pending_not_ready","code":code,"original_submit_attempted":false,
                "task_passed":false,"provider_catalog":"must be prepared through the authorized original owner; no fixture substitute"});
            fs::write(
                inputs.root.join("original-task-pending.json"),
                serde_json::to_vec_pretty(&pending).unwrap(),
            )
            .unwrap();
            consumer.retire_display().unwrap();
            drop(consumer);
            client.finish();
            drop(authorization);
            drop(context);
            issuer.finish();
            host.finish();
            return Err(code);
        }
    };
    let (bytes, first, last) = owned_text_input();
    let source = inputs.root.join("owned-task-input.txt");
    fs::write(&source, &bytes).unwrap();
    let binding = consumer
        .select_asset_work("owned-task-input", "owned-task-input", &source)
        .unwrap()
        .run()
        .unwrap();
    let original_display = consumer.facts().unwrap();
    assert_eq!(binding.handle.mime_type, "text/plain");
    assert_eq!(binding.handle.sha256, hex(&Sha256::digest(&bytes)));
    quota(&host, &member, 1);

    let key = format!("owned-real-task-{}", ipc::random_hex(16).unwrap());
    let before = status(&consumer, &key, None);
    assert_eq!(
        before["state"], "not_found",
        "this is a newly generated first intent, not recovered unknown work"
    );
    let original_ref = before["execution_ref"].as_str().unwrap().to_owned();
    fs::write(
        inputs.root.join("original-task-intent.json"),
        serde_json::to_vec_pretty(&json!({
            "caller_idempotency_key":key,"execution_ref":original_ref,"before_submit":before,
        "submit_attempts":0,"input_binding":binding,"originating_instance":original_display
        }))
        .unwrap(),
    )
    .unwrap();
    let task_type = yichen_components::embedded_author_manifests()
        .unwrap()
        .into_iter()
        .find(|author| author.component_id == COMPONENT)
        .unwrap()
        .task_types
        .into_iter()
        .find(|task| task.type_id == "yichen.entry_wordbook.answer")
        .unwrap();
    // Persist the one original attempt before RPC. A lost ACK is recovered
    // with this same key/ref; no error path calls Submit or allocates a new key.
    fs::write(
        inputs.root.join("original-task-attempt.json"),
        serde_json::to_vec_pretty(&json!({
            "caller_idempotency_key":key,"execution_ref":original_ref,"submit_attempts":1,
            "outcome":"unknown_until_the_original_response_or_status_proves_it"
        }))
        .unwrap(),
    )
    .unwrap();
    let submitted = consumer.task_submit("owned-original-task-submit", json!({
        "task_type_id":task_type.type_id,"caller_idempotency_key":key,
        "goal":"Read the attached owned text input. Report its byte size, SHA256, and the exact FIRST_OWNED_TOKEN and LAST_OWNED_TOKEN from the actual input. Do not use browser, screen, native desktop or any external resource. Do not modify any file.",
        "acceptance_contract":{"summary":"Report the actual owned text input metadata and its two tokens.",
            "criteria":["Read the attached input and report both exact tokens.","Report its exact byte size and SHA256."],
            "forbidden_outcomes":["Access any external resource, browser, screen or native desktop.","Modify a file.","Invent a token or claim reading without reading."]},
        "context":{},"business_input":{},"asset_bindings":[binding]
    })).unwrap();
    assert_eq!(submitted["schema_version"], "2.0");
    assert_eq!(submitted["operation"], "llm.task.submit.result");
    assert_eq!(submitted["task_port_ref"], TASK_PORT);
    assert_eq!(submitted["caller_idempotency_key"], key);
    assert_eq!(submitted["execution_ref"], original_ref);
    assert_eq!(submitted["admitted"], true);
    assert_eq!(submitted["disposition"], "admitted");
    assert_eq!(submitted["lifecycle_state"], "queued");
    assert_eq!(submitted["retryable"], false);
    assert!(submitted["error"].is_null());
    let initial_pin = actual_pin(&host, &original_ref, &binding);
    fs::write(
        inputs.root.join("original-task-admitted.json"),
        serde_json::to_vec_pretty(&json!({
            "submit":submitted,"original_input_pin":initial_pin,"submit_attempts":1
        }))
        .unwrap(),
    )
    .unwrap();
    consumer.retire_display().unwrap();
    quota(&host, &member, 0);
    let detached_pin = actual_pin(&host, &original_ref, &binding);
    let new_display = consumer
        .reopen(&client.selected(&known.workspace_id))
        .unwrap();
    assert_ne!(new_display.instance_id, original_display.instance_id);
    quota(&host, &member, 1);
    let continued_status = status(&consumer, &key, Some(&original_ref));
    assert_eq!(continued_status["state"], "current");
    let discovered = discover_original(&consumer, &key, &original_ref);
    let terminal = wait_for_actual_terminal(&consumer, &original_ref);
    let reports = consumer.task_report_pull(&original_ref).unwrap();
    assert_eq!(reports["schema_version"], "2.0");
    assert_eq!(reports["operation"], "llm.task.terminal-report.pull.result");
    let reports_array = reports["reports"].as_array().unwrap();
    assert_eq!(reports_array.len(), 1);
    let report = &reports_array[0];
    assert_eq!(report["schema_version"], "terminal-report.v1");
    assert_eq!(report["execution_ref"], original_ref);
    assert_eq!(report["terminal_disposition"], "completed");
    let summary = report["result_summary"].as_str().unwrap();
    assert!(
        summary.contains(&first)
            && summary.contains(&last)
            && summary.contains("4097")
            && summary
                .to_ascii_lowercase()
                .contains(&binding.handle.sha256),
        "a real original terminal report must demonstrate consumption, not merely echo binding metadata"
    );
    let acknowledged = consumer
        .task_report_ack(
            &format!("{key}-report"),
            report["report_ref"].as_str().unwrap(),
        )
        .unwrap();
    assert_eq!(acknowledged["schema_version"], "2.0");
    assert_eq!(
        acknowledged["operation"],
        "llm.task.terminal-report.ack.result"
    );
    assert_eq!(acknowledged["report_ref"], report["report_ref"]);
    assert_eq!(
        acknowledged["caller_idempotency_key"],
        format!("{key}-report")
    );
    assert_eq!(acknowledged["disposition"], "accepted");
    assert_eq!(acknowledged["acknowledged"], true);
    assert!(acknowledged["error"].is_null());

    runtime.restart_original_owner();
    consumer.retire_display().unwrap();
    quota(&host, &member, 0);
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
    let historical = status(&consumer, &key, Some(&original_ref));
    assert_eq!(
        historical["state"], "historical",
        "the original restarted coordinator must not reconstruct executable work"
    );
    let historical_discovery = discover_original(&consumer, &key, &original_ref);
    let history = consumer.task_get(&original_ref).unwrap();
    assert_eq!(history["execution_ref"], original_ref);
    assert_eq!(history["disposition"], "final");
    assert_eq!(history["task"]["terminal_disposition"], "completed");
    let result = json!({"status":"actual_task_verified","submit_attempts":1,
        "original_ref":original_ref,"original_key":key,"submit":submitted,
        "original_display":original_display,"new_display":new_display,
        "initial_pin":initial_pin,"detached_pin":detached_pin,"continued_status":continued_status,
        "discovery":discovered,"terminal":terminal,"reports":reports,"acknowledged":acknowledged,
        "restart_status":historical,"restart_discovery":historical_discovery,"history":history,
        "semantic_scope":"accepted task input pin survives view closure; not durable saved attachment reuse"});
    consumer.retire_display().unwrap();
    quota(&host, &member, 0);
    drop(consumer);
    client.finish();
    runtime.finish();
    drop(authorization);
    drop(context);
    issuer.finish();
    host.finish();
    fs::write(
        inputs.root.join("original-task-results.json"),
        serde_json::to_vec_pretty(&result).unwrap(),
    )
    .unwrap();
    Ok(result)
}

#[test]
#[ignore = "separate original native restricted-sidecar/provider stage; requires explicitly scheduled real authorized configuration, never a mock admitted response"]
fn real_original_restricted_task_pin_survives_display_and_recovers_history() {
    match run() {
        Ok(_) => {}
        Err(code) => {
            panic!("Task stage PENDING/NOT-READY, not a passed admission/provider test: {code}")
        }
    }
}
