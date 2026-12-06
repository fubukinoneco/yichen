use super::*;
use crate::auth::AuthenticatedInterconnectScope;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use yichen_contracts::{
    ActivityContextEnvelope, ActivityContextProjection, ActivitySurfaceKind, ActivitySurfaceRef,
    BeichenConversationAttachment,
    SystemFilePickerFilter, SystemFilePickerMode, SystemFilePickerRegisterRequest,
    SystemFilePickerRequest, ACTIVITY_CONTEXT_SCHEMA_VERSION,
};
use yichen_runtime::{DataDirectory, DataRootLayout};

// Reuse the original isolated identity, secret-store, PG and supervised sidecar builder.
mod bootstrap {
    include!("xingshi_migration_app_fixture/bootstrap.rs");
}
use bootstrap::NativeApp;

fn command<T>(name: &'static str, id: String, payload: T) -> CommandEnvelope<T> {
    CommandEnvelope::new(ipc::fresh_trace().unwrap(), id, name, payload).unwrap()
}

fn succeeded<T>(response: CommandResponseEnvelope<T>) -> T {
    match response.outcome {
        CommandOutcome::Succeeded { data } => data,
        CommandOutcome::Failed { error } => {
            panic!("original native command failed: {}", error.code)
        }
    }
}

fn retain(root: &std::path::Path, name: &str, evidence: &impl serde::Serialize) {
    fs::write(
        root.join(name),
        serde_json::to_vec_pretty(evidence).unwrap(),
    )
    .unwrap();
}

fn render_prompt(
    python: &std::path::Path,
    workspace: &std::path::Path,
    packet: &std::path::Path,
    root: &std::path::Path,
    phase: &str,
    attachment_id: &str,
) -> String {
    let target = root.join(format!("{phase}-prompt.txt"));
    let output = std::process::Command::new(python)
        .arg(workspace.join("tests/fixtures/beichen_provider_closure_app_worker.py"))
        .args(["--render-prompt"])
        .arg(packet)
        .arg(phase)
        .arg(attachment_id)
        .arg(&target)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "synthetic prompt preparation failed"
    );
    fs::read_to_string(target).unwrap()
}

fn send(
    host: &NativeApp,
    packet: &Value,
    phase: &str,
    text: String,
    attachment: BeichenConversationAttachment,
) {
    let request_id = packet["requests"][phase].as_str().unwrap().to_owned();
    let accepted = succeeded(
        accept_beichen_conversation(
            host.app.handle().clone(),
            host.app.state::<DesktopIdentityState>(),
            host.app.state::<DesktopModeState>(),
            host.app.state::<DesktopBeichenState>(),
            host.app.state::<DesktopWorkspaceState>(),
            host.app.state::<ConversationAttachmentStore>(),
            host.app
                .state::<beichen_conversation_inbox::ConversationTerminalInbox>(),
            false,
            command(
                BEICHEN_CONVERSATION_SEND_COMMAND,
                format!("{request_id}-send"),
                BeichenConversationSendRequest {
                    request_id: request_id.clone(),
                    session_id: packet["session_id"].as_str().unwrap().to_owned(),
                    text,
                    attachments: vec![attachment],
                    context_text: String::new(),
                    context_attachments: Vec::new(),
                    speech_input: false,
                    speech_output: false,
                    speech_voice_id: None,
                    interaction_response: None,
                    activity_context: ActivityContextEnvelope {
                        projection: ActivityContextProjection {
                            schema_version: ACTIVITY_CONTEXT_SCHEMA_VERSION,
                            surface: ActivitySurfaceRef {
                                kind: ActivitySurfaceKind::Desktop,
                                surface_id: "desktop:synthetic-beichen-closure".into(),
                                title: "Synthetic original native closure".into(),
                            },
                            workspace: None,
                            component: None,
                            selection: None,
                            available_capabilities: Vec::new(),
                            fields: Vec::new(),
                        },
                        authorized_objects: Vec::new(),
                    },
                },
            ),
        )
        .unwrap(),
    );
    assert_eq!(
        accepted.request_id, request_id,
        "only the original send creates accepted"
    );
}

fn wait_terminal(
    host: &NativeApp,
    request_id: &str,
    deadline: Instant,
) -> BeichenConversationTerminalDelivery {
    loop {
        let pending = succeeded(
            beichen_conversation_terminal_pull(
                host.app.state::<DesktopIdentityState>(),
                host.app.state::<DesktopModeState>(),
                host.app
                    .state::<beichen_conversation_inbox::ConversationTerminalInbox>(),
                command(
                    BEICHEN_CONVERSATION_TERMINAL_PULL_COMMAND,
                    format!("{request_id}-pull"),
                    BeichenConversationTerminalPullRequest {},
                ),
            )
            .unwrap(),
        );
        if let Some(delivery) = pending
            .deliveries
            .into_iter()
            .find(|item| item.delivery_id == request_id)
        {
            let terminal = delivery.updates.last().expect("original terminal update");
            assert_eq!(
                terminal.kind,
                BeichenConversationUpdateKind::Completed,
                "original native terminal code: {:?}",
                terminal.code
            );
            return delivery;
        }
        if Instant::now() >= deadline {
            let _ = beichen_conversation_cancel(
                host.app.state::<DesktopIdentityState>(),
                host.app.state::<DesktopModeState>(),
                host.app.state::<DesktopBeichenState>(),
                command(
                    BEICHEN_CONVERSATION_CANCEL_COMMAND,
                    format!("{request_id}-cancel"),
                    BeichenConversationCancelRequest {
                        request_id: request_id.to_owned(),
                    },
                ),
            );
            panic!("synthetic native run deadline reached; no retry or restart");
        }
        host.app
            .state::<DesktopBeichenState>()
            .migration_fixture_pump(&host.scope.native.owner_person_id)
            .unwrap();
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn output_attachment(
    delivery: &BeichenConversationTerminalDelivery,
) -> BeichenConversationAttachment {
    let attachments: Vec<_> = delivery
        .updates
        .iter()
        .filter_map(|update| update.attachment.clone())
        .collect();
    assert_eq!(
        attachments.len(),
        1,
        "one original package attachment, not a model path"
    );
    let attachment = attachments.into_iter().next().unwrap();
    assert!(attachment.display_name.ends_with(".zip"));
    attachment
}

#[test]
#[ignore = "independently approved synthetic Windows App/PG; live mode additionally requires bounded provider approval"]
fn real_native_author_package_attachment_and_business_owner() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap();
    let packet_path = PathBuf::from(
        std::env::var_os("YICHEN_BEICHEN_CLOSURE_PACKET")
            .expect("explicit prepared closure packet required"),
    )
    .canonicalize()
    .unwrap();
    let packet: Value = serde_json::from_slice(&fs::read(&packet_path).unwrap()).unwrap();
    let root = PathBuf::from(packet["owned_root"].as_str().unwrap())
        .canonicalize()
        .unwrap();
    assert_eq!(packet_path, root.join("closure-packet.json"));
    let approved = workspace
        .join(".validation/beichen-provider-closure-20261009")
        .canonicalize()
        .unwrap();
    assert_eq!(
        root.parent(),
        Some(approved.as_path()),
        "only an owned fixture packet under the reserved root"
    );
    assert_eq!(packet["native_filter"], "beichen_provider_closure_app_fixture::real_native_author_package_attachment_and_business_owner");
    assert!(matches!(packet["mode"].as_str(), Some("fake" | "live")));
    if packet["mode"] == "live" {
        assert_eq!(
            std::env::var("YICHEN_BEICHEN_CLOSURE_LIVE_APPROVED")
                .ok()
                .as_deref(),
            packet["marker"].as_str(),
            "this opt-in does not substitute for human budget approval"
        );
    }
    assert!(
        !root.join("native-data").exists() && !root.join("sidecar-runtime").exists(),
        "never replay a previous App/PG or paid fixture"
    );
    let python = PathBuf::from(
        std::env::var_os("YICHEN_TEST_PYTHON").expect("explicit fixture Python required"),
    )
    .canonicalize()
    .unwrap();
    let postgres_runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME")
            .expect("explicit isolated PostgreSQL runtime required"),
    )
    .canonicalize()
    .unwrap();
    assert_eq!(
        postgres_runtime,
        workspace
            .join("var/vendor/postgresql-17.10-windows-x86_64")
            .canonicalize()
            .unwrap()
    );
    let runtime = root.join("sidecar-runtime");
    fs::create_dir_all(runtime.join("_internal/core/beichen_hub")).unwrap();
    let compiled = std::process::Command::new("rustc")
        .arg("--edition=2021")
        .arg(workspace.join("tests/fixtures/beichen_provider_closure_app_launcher.rs"))
        .arg("-o")
        .arg(runtime.join("beichen-sidecar.exe"))
        .output()
        .unwrap();
    assert!(
        compiled.status.success(),
        "isolated fixture launcher compilation failed"
    );
    let mut host = NativeApp::new(&root.join("native-data"), &postgres_runtime, runtime);
    let layout = DataRootLayout::resolve(
        &std::env::current_exe().unwrap(),
        Some(&root.join("native-data")),
    )
    .unwrap();
    assert!(host.app.manage(DesktopModeState::new(&layout).unwrap()));
    assert!(host.app.manage(DesktopWorkspaceState::default()));
    assert!(host.app.manage(
        ConversationAttachmentStore::new(
            layout.directory(DataDirectory::BeichenSidecar),
            host.app
                .state::<crate::file_picker::DesktopFilePickerState>()
                .registry(),
        )
        .unwrap()
    ));
    assert!(host
        .app
        .manage(beichen_conversation_inbox::ConversationTerminalInbox::new(
            layout
                .data_root()
                .join("runtime_state/beichen_hub/desktop_conversation_terminal_inbox.json"),
        )));
    let batch_deadline = Instant::now() + Duration::from_secs(1080);
    host.app
        .state::<crate::xingshi_formal::DesktopXingshiFormalState>()
        .start_supervisor(host.app.handle().clone())
        .unwrap();
    let binding_deadline = Instant::now() + Duration::from_secs(60);
    loop {
        host.app
            .state::<DesktopBeichenState>()
            .migration_fixture_pump(&host.scope.native.owner_person_id)
            .unwrap();
        if host
            .app
            .state::<DesktopBeichenState>()
            .cognition_chain_observation_scope()
            .ok()
            == Some((
                host.scope.native.owner_person_id.clone(),
                host.scope.native.personal_workspace_id.clone(),
            ))
        {
            break;
        }
        assert!(
            Instant::now() < binding_deadline,
            "original native cognition/governance owner did not attach"
        );
        std::thread::sleep(Duration::from_millis(500));
    }
    assert_eq!(host.probe("read")["budget"]["attempt_reservations"], 0);
    let selection = succeeded(
        host.app
            .state::<crate::file_picker::DesktopFilePickerState>()
            .handle_register(
                command(
                    crate::file_picker::SYSTEM_FILE_PICKER_REGISTER_COMMAND,
                    "closure-picker-register".into(),
                    SystemFilePickerRegisterRequest {
                        component_scope: None,
                        request: SystemFilePickerRequest {
                            request_id: "closure-picker-request".into(),
                            mode: SystemFilePickerMode::Files,
                            multiple: false,
                            recursive: false,
                            title: None,
                            filters: vec![SystemFilePickerFilter {
                                name: "ZIP".into(),
                                extensions: vec!["zip".into()],
                            }],
                            purpose: "resource.import".into(),
                        },
                        selected_paths: vec![root
                            .join("synthetic-materials.zip")
                            .to_string_lossy()
                            .into_owned()],
                    },
                ),
                Some(&host.scope.native.owner_person_id),
            )
            .unwrap(),
    );
    assert_eq!(selection.items.len(), 1);
    let staged = succeeded(
        beichen_conversation_attachment_stage(
            host.app.state::<DesktopIdentityState>(),
            host.app.state::<DesktopBeichenState>(),
            host.app.state::<DesktopFilePickerState>(),
            host.app.state::<ConversationAttachmentStore>(),
            command(
                BEICHEN_CONVERSATION_ATTACHMENT_STAGE_COMMAND,
                "closure-native-attachment-stage".into(),
                BeichenConversationAttachmentStageRequest {
                    item_refs: vec![selection.items[0].item_ref.clone()],
                    session_id: None,
                },
            ),
        )
        .unwrap(),
    );
    assert_eq!(staged.attachments.len(), 1);
    retain(&root, "native-staged-material.json", &staged);
    let material = staged.attachments.into_iter().next().unwrap();
    let prompt = render_prompt(
        &python,
        &workspace,
        &packet_path,
        &root,
        "producer",
        &material.attachment_id,
    );
    send(&host, &packet, "producer", prompt, material);
    let producer = wait_terminal(
        &host,
        packet["requests"]["producer"].as_str().unwrap(),
        batch_deadline.min(Instant::now() + Duration::from_secs(480)),
    );
    retain(&root, "native-producer-terminal.json", &producer);
    let exported = output_attachment(&producer);
    assert_eq!(
        host.probe("read")["producer"]["ordinary_registered_and_used"],
        true
    );
    crate::xingshi_formal::sync_formal_memory_before_conversation(
        host.app.handle(),
        &host.scope.native.owner_person_id,
        "closure-native-source-sync",
        &ipc::fresh_trace().unwrap(),
    )
    .unwrap();
    let prompt = render_prompt(
        &python,
        &workspace,
        &packet_path,
        &root,
        "consumer",
        &exported.attachment_id,
    );
    send(&host, &packet, "consumer", prompt, exported);
    let consumer = wait_terminal(
        &host,
        packet["requests"]["consumer"].as_str().unwrap(),
        batch_deadline.min(Instant::now() + Duration::from_secs(480)),
    );
    retain(&root, "native-consumer-terminal.json", &consumer);
    output_attachment(&consumer);
    let evidence = host.probe("read");
    assert_eq!(
        evidence["completed"], true,
        "original tool/effect/CAS evidence, not assistant prose"
    );
    assert_eq!(evidence["budget"]["run_count"], 2);
    assert!(evidence["budget"]["attempt_reservations"].as_u64().unwrap() <= 18);
    let readback = succeeded(
        crate::xingshi_formal::xingshi_formal_business_query(
            host.app.handle().clone(),
            host.app.state::<DesktopIdentityState>(),
            host.app
                .state::<crate::xingshi_formal::DesktopXingshiFormalState>(),
            command(
                "xingshi.formal.business.query",
                "closure-native-owner-readback".into(),
                crate::xingshi_formal::XingshiBusinessQueryRequest {
                    dataset: "temporary_knowledge".into(),
                    query_text: Some(packet["marker"].as_str().unwrap().into()),
                    organization_id: None,
                    activity_scope: None,
                    limit: 5,
                    offset: 0,
                    max_output_bytes: yichen_xingshi_runtime::BUSINESS_QUERY_MAX_OUTPUT_BYTES,
                },
            ),
        )
        .unwrap(),
    );
    let rows = readback["records"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["record_id"], evidence["consumer"]["record_id"]);
    assert_eq!(rows[0]["content"], evidence["consumer"]["content"]);
    let (mut inspect, _) = host
        .app
        .state::<DesktopPostgresState>()
        .connect_xingshi_migration_clients_for_scope(&host.scope)
        .unwrap();
    let receipt_rows = inspect.query(
        "SELECT mutation_id, action FROM yichen_xingshi.business_mutation_receipts WHERE workspace_id=$1 AND dataset='temporary_knowledge' AND record_id=$2 ORDER BY action",
        &[&host.scope.profile.workspace_database_key(), &evidence["consumer"]["record_id"].as_str().unwrap()],
    ).unwrap();
    let receipts: Vec<(String, String)> = receipt_rows
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(
        receipts.len(),
        2,
        "stale CAS has no committed business receipt"
    );
    assert_eq!(
        receipts
            .iter()
            .map(|(_, action)| action.as_str())
            .collect::<Vec<_>>(),
        vec!["create", "update"]
    );
    assert!(receipts
        .iter()
        .all(|(id, _)| evidence["consumer"]["mutation_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(id))));
    assert_eq!(inspect.query_one("SELECT count(*) FROM yichen_xingshi.business_mutation_receipts WHERE workspace_id=$1", &[&host.scope.native.personal_workspace_id]).unwrap().get::<_, i64>(0), 0, "personal ID is never the database owner key");
    retain(&root, "native-business-owner-readback.json", &readback);
    retain(&root, "native-business-owner-receipts.json", &receipts);
    drop(inspect);
    println!("B01/B02/B04-B06 closure retained at {}; mode={}; original native pipeline, not installed/UI evidence", root.display(), packet["mode"]);
    host.finish();
    let presence = host
        .app
        .state::<DesktopBeichenState>()
        .process_presence_snapshot()
        .unwrap()
        .unwrap();
    assert_eq!(presence.phase, yichen_runtime::ProcessPhase::Stopped);
    assert!(!presence.conversation_active);
    assert_eq!(
        host.app
            .state::<DesktopBeichenState>()
            .xingshi_formal_host_authority_count_for_test(),
        0
    );
    let worker_exit: Value =
        serde_json::from_slice(&fs::read(root.join("closure-worker-exit.json")).unwrap()).unwrap();
    assert_eq!(worker_exit["original_application_stop_returned"], true);
    assert_eq!(worker_exit["original_manager_close_returned"], true);
    assert_eq!(
        worker_exit["budget"]["attempt_reservations"],
        evidence["budget"]["attempt_reservations"]
    );
    retain(
        &root,
        "native-exit-evidence.json",
        &json!({
            "owned_pg_postmaster_pid_absent": !host.cluster.join("postmaster.pid").exists(),
            "original_beichen_process_phase": format!("{:?}", presence.phase),
            "conversation_active": presence.conversation_active,
            "original_formal_host_authorities_remaining": 0,
            "worker_exit": worker_exit,
            "scope": "only_this_synthetic_fixture_stopped_no_old_device_cleanup",
        }),
    );
}
