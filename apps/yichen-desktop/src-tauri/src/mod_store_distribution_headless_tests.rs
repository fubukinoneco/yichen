//! Exact local sample 03 owner/warehouse rehearsal, with no desktop or remote service.

use std::fs::{self, OpenOptions};
use std::io::{Cursor, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::ModPendingInstallStatus as Status;
use yichen_identity::{IdentityProfileService, PersonId};
use yichen_mod_store::{
    ModStoreErrorKind as ErrorKind, OwnedArchiveBinding, OwnedArchiveReceipt, PostgresModStore,
    RuntimeReviewEvidence, RuntimeReviewMaterial, mod_store_migration_set,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    PostgresStartOutcome, PostgresStopOutcome, WorkspaceDatabaseKey,
};
use yichen_runtime::{ExitCause, StopReason};
use zip::{ZipWriter, write::SimpleFileOptions};

use super::*;
use crate::auth::{AuthenticatedInterconnectScope, AuthenticatedNativeIdentityContext};
use crate::conversation_workbench::identity_payload;
use crate::mod_store_installation_runtime::RepositoryPluginCandidate;

const FIXTURES: &str = "work/project-plugin-acceptance";
const SAMPLE: &str = "samples/03-generic-headless.zip";
const OUTER_SHA: &str = "0cd4c5be7ca1b2ea403ce251e6c55f765a0493a397f37cb1daa0c7f09a50d852";
const INNER_SHA: &str = "838e48463f0d3a9331af209d10d4fa97f779d4b07fdbd3a8e6ace6f039e92829";
const PLUGIN_ID: &str = "user.project_portable_qa_headless";

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn path_from_env(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).expect("run with the workspace artifacts wrapper"))
        .canonicalize()
        .expect("existing managed directory")
}

fn write_receipt(evidence: &Path, name: &str, report: &Value) {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(evidence.join(name))
        .expect("fresh durable evidence file");
    serde_json::to_writer_pretty(file, report).expect("write receipt");
}

fn synthetic_scope(root: &Path) -> AuthenticatedInterconnectScope {
    // Provision only a disposable profile shape, never an identity, login, or OS secret.
    let identities = root.join("profile-fixture");
    let workspaces = root.join("workspace-fixture");
    fs::create_dir(&identities).unwrap();
    fs::create_dir(&workspaces).unwrap();
    let person = PersonId::parse("a".repeat(64)).unwrap();
    let profile = IdentityProfileService::new()
        .open_or_create_provisioned(&identities, &workspaces, &person)
        .unwrap();
    let synthetic = profile.profile().clone();
    profile.rollback().expect("retire temporary profile metadata");
    fs::remove_dir(identities).unwrap();
    fs::remove_dir(workspaces).unwrap();
    AuthenticatedInterconnectScope {
        epoch: "headless-03-test-epoch".into(),
        native: AuthenticatedNativeIdentityContext {
            owner_person_id: person.as_str().into(),
            native_principal_id: "headless-03-test-principal".into(),
            device_id: "headless-03-test-device".into(),
            account_name: "headless-03-fixture".into(),
            display_name: "Headless 03 fixture".into(),
            personal_workspace_id: synthetic.personal_workspace_id().into(),
        },
        profile: synthetic,
        identity_public_key: String::new(),
        device_public_key: String::new(),
    }
}

fn ordinary_zip() -> Vec<u8> {
    let mut out = ZipWriter::new(Cursor::new(Vec::new()));
    out.start_file("readme.txt", SimpleFileOptions::default()).unwrap();
    out.write_all(b"Ordinary ZIP with a plain text file.").unwrap();
    out.finish().unwrap().into_inner()
}

fn fixture_owner(workspace: &Path, root: &Path, scope: &AuthenticatedInterconnectScope, request: Value) -> Value {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = Command::new("python")
        .args(["-I", "-B"])
        .arg(workspace.join(FIXTURES).join("check_generic_headless_owner.py"))
        .arg(root)
        .current_dir(workspace)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start isolated Python owner");
    let envelope = json!({
        "native_frame": identity_payload(scope, "conversation.framework.plugin.list", json!({})),
        "request": request,
    });
    serde_json::to_writer(child.stdin.take().unwrap(), &envelope).expect("send isolated fixture input");
    let response = child.wait_with_output().expect("reap Python fixture");
    assert!(response.status.success(), "owner fixture failed: {}", String::from_utf8_lossy(&response.stderr));
    serde_json::from_slice(&response.stdout).expect("owner fixture response")
}

fn synthetic_review(binding: &OwnedArchiveBinding) -> RuntimeReviewEvidence {
    let (review_id, task_ref, execution_ref, report_ref, ack) = (
        "fixture:sample03:review", "fixture:sample03:external", "fixture:sample03:task",
        "fixture:sample03:terminal", "fixture:sample03:ack",
    );
    // Exercise the warehouse's original ACK precondition using test-only data.
    // This is not a Workbench run, a review verdict, or a human approval.
    RuntimeReviewEvidence {
        material: RuntimeReviewMaterial {
            review_id: review_id.into(),
            task_ref: task_ref.into(),
            execution_ref: execution_ref.into(),
            report_ref: report_ref.into(),
            collected_at_unix_ms: 8,
            original_request: json!({"schema_version":"2.0","operation":"llm.task.submit","external_task_ref":task_ref,
                "business_input":{"package_review":{"owned_archive":binding}}}),
            original_task: json!({"schema_version":"2.0","operation":"llm.task.get.result","disposition":"found",
                "execution_ref":execution_ref,"error":null,"task":{"execution_ref":execution_ref,
                "lifecycle_state":"terminal","terminal_disposition":"completed","task_port_ref":"port:llm-workbench-module-v2"}}),
            original_report: json!({"schema_version":"terminal-report.v1","execution_ref":execution_ref,
                "report_ref":report_ref,"external_task_ref":task_ref,"task_port_ref":"port:llm-workbench-module-v2",
                "terminal_disposition":"completed","acceptance_coverage_verified":true,
                "required_evidence_committed":true,"structured_self_review_committed":true,"result_summary":"synthetic test only"}),
        },
        reviewed_at_unix_ms: 10,
        acknowledgement_request: json!({"schema_version":"2.0","operation":"llm.task.terminal-report.ack",
            "caller_idempotency_key":ack,"report_ref":report_ref,"disposition":"accepted","reason":null}),
        acknowledgement_response: json!({"schema_version":"2.0","operation":"llm.task.terminal-report.ack.result",
            "caller_idempotency_key":ack,"report_ref":report_ref,"disposition":"accepted",
            "acknowledged":true,"acknowledged_at_unix_ms":9,"error":null}),
    }
}

fn run(workspace: &Path, root: &Path, manager: &PostgresProcessManager, sample: &[u8]) -> Value {
    let scope = synthetic_scope(root);
    let catalog = manager.database_catalog().unwrap();
    let database_key = WorkspaceDatabaseKey::new(scope.profile.workspace_database_key()).unwrap();
    let target = DatabaseTarget::workspace(&database_key);
    catalog.ensure_workspace_database(&database_key).unwrap();
    let migration = catalog.apply_migrations(&target, &mod_store_migration_set().unwrap()).unwrap();
    let mut inspection = catalog.connect(&target).unwrap();
    let host = CapturedInstallationHost {
        scope,
        original_store: Arc::new(PostgresModStore::new(catalog.connect(&target).unwrap())),
    };
    let store = &host.original_store;
    let owner = host.owner();

    let (navigation, original) = checked_original(sample).expect("read exact source using desktop preview parser");
    assert_eq!(navigation.source.kind, DistributionKind::ConversationPlugin);
    assert_eq!(navigation.source.package_id, PLUGIN_ID);
    assert_eq!(navigation.source.version, "1.0.0");
    assert_eq!(navigation.original_sha256, INNER_SHA);
    assert_eq!(navigation.original_bytes, 345);
    assert!(navigation.source.components.is_empty() && navigation.source.windows.is_empty() && navigation.source.declared_skills.is_empty());
    let preview = preview_text(&navigation);
    assert!(preview.contains(INNER_SHA));
    let ordinary = ordinary_zip();
    assert_eq!(checked_original(&ordinary).unwrap_err(), INVALID);
    assert_eq!(stage_picked_archive(store, &host.scope, &ordinary).unwrap_err(), "mod_store.owned_archive_invalid");
    assert!(store.list_pending().unwrap().records.is_empty(), "inspecting or rejecting a ZIP must not stage it");

    // Accept the staging precondition at the fixture boundary, not in a native dialog.
    let pending = stage_picked_archive(store, &host.scope, &original).expect("stage as a pending candidate");
    assert_eq!(pending.status, Status::NeedsLlmReview);
    assert_eq!(pending.pending_id, format!("archive.{INNER_SHA}"));
    assert_eq!(pending.package.zip_sha256, INNER_SHA);
    assert_eq!(pending.package.package_kind, ModPackageKind::ConversationPlugin);
    assert_eq!(stage_picked_archive(store, &host.scope, &original).unwrap(), pending);
    assert_eq!(store.list_pending().unwrap().records, vec![pending.clone()]);
    assert!(store.runtime_catalog_snapshot(&owner).unwrap().heads.is_empty());
    let unregistered: i64 = inspection.query_one("SELECT count(*) FROM yichen_mod_store.installed_packages", &[]).unwrap().get(0);
    assert_eq!(unregistered, 0);

    let mut export = ExportRequest {
        contract_version: 1,
        pending_id: pending.pending_id.clone(),
        expected_zip_sha256: "0".repeat(64),
    };
    assert_eq!(original_export(&host, &export).unwrap_err(), CHANGED);
    export.expected_zip_sha256 = INNER_SHA.into();
    for other_person in [true, false] {
        let mut foreign = host.scope.clone();
        if other_person {
            foreign.native.owner_person_id = "b".repeat(64);
        } else {
            foreign.native.personal_workspace_id = "0".repeat(32);
        }
        let foreign = CapturedInstallationHost { scope: foreign, original_store: Arc::clone(store) };
        assert_eq!(
            original_export(&foreign, &export).unwrap_err(),
            "mod_store.component_runtime_owner_denied",
        );
    }
    let (source, warehouse_zip) = original_export(&host, &export).expect("export exact acquired file from warehouse");
    let exported = codec::encode(source, &warehouse_zip).unwrap();
    let (export_nav, export_inner) = checked_original(&exported).unwrap();
    assert_eq!(export_nav, navigation);
    assert_eq!(export_inner, original);

    let captured = fixture_owner(workspace, root, &host.scope, json!({
        "phase":"inspect", "pending_id":pending.pending_id, "zip_base64":STANDARD.encode(warehouse_zip.as_ref()),
    }));
    let owner_candidate: RepositoryPluginCandidate = serde_json::from_value(captured["preview"].clone()).unwrap();
    let binding = owner_candidate.binding();
    assert_eq!(binding.pending_id, pending.pending_id);
    assert_eq!(binding.zip_sha256, pending.package.zip_sha256);
    assert_eq!(binding.package_id, pending.package.package_id);
    assert_eq!(binding.version, pending.package.version_label);
    binding.validate().unwrap();

    let review = synthetic_review(&binding);
    let review_id = &review.material.review_id;
    let delivery_id = "d".repeat(32);
    let begin = || store.begin_owned_archive_delivery(&owner, &binding, review_id, &delivery_id, 12);
    assert_eq!(begin().unwrap_err().kind(), ErrorKind::NotFound);
    store.record_owned_archive_review_material(&owner, &binding, &review.material).unwrap();
    let saved = store.owned_archive_review(&owner, &pending.pending_id, review_id).unwrap();
    assert_eq!(saved.material, review.material);
    assert!(!saved.accepted_ack_stored);
    assert_eq!(begin().unwrap_err().kind(), ErrorKind::StateConflict);
    store.accept_owned_archive_review(&owner, &binding, &review).unwrap();
    assert_eq!(store.pending_install_record(&pending.pending_id).unwrap().status, Status::AwaitingUserConfirmation);
    assert!(store.owned_archive_delivery(&owner, &pending.pending_id).unwrap().is_none());

    // At this boundary only, model output/ACK and positive dialog input are synthetic.
    let start = begin().expect("begin one durable handoff after the fixture confirmation");
    assert_eq!(store.pending_install_record(&pending.pending_id).unwrap().status, Status::Installing);
    assert_eq!(begin().unwrap_err().kind(), ErrorKind::StateConflict);
    let delivered = fixture_owner(workspace, root, &host.scope, json!({
        "phase":"deliver","pending_id":pending.pending_id,"zip_base64":STANDARD.encode(warehouse_zip.as_ref()),
        "binding":binding,"start":start,
    }));
    let receipt: OwnedArchiveReceipt = serde_json::from_value(delivered["receipt"].clone()).unwrap();
    assert!(!receipt.active);
    store.complete_owned_archive_delivery(&owner, &start, &receipt, 13).unwrap();
    assert!(store.list_pending().unwrap().records.is_empty());
    assert_eq!(store.owned_archive_delivery(&owner, &pending.pending_id).unwrap(), Some((start, Some(receipt.clone()))));
    let installed = inspection.query_one("SELECT package_id,active FROM yichen_mod_store.installed_packages", &[]).unwrap();
    assert_eq!(installed.get::<_, &str>(0), PLUGIN_ID);
    assert!(!installed.get::<_, bool>(1));
    assert!(store.runtime_catalog_snapshot(&owner).unwrap().heads.is_empty());

    let removed = fixture_owner(workspace, root, &host.scope, json!({
        "phase":"remove","receipt":receipt,
    }));
    json!({
        "source_package_version":env!("CARGO_PKG_VERSION"),
        "scope":"current-source desktop archive handlers, private conversation owner, and fresh local warehouse",
        "sample":format!("{FIXTURES}/{SAMPLE}"),
        "outer_sha256":OUTER_SHA,"outer_bytes":sample.len(),
        "original_sha256":INNER_SHA,"original_bytes":original.len(),
        "navigation":navigation,"preview_text":preview,
        "pending_record":pending,
        "warehouse_schema_version":migration.current_version,
        "exported_outer_sha256":digest(&exported),
        "exported_original_sha256":digest(&export_inner),
        "outer_matches_sample":exported == sample,
        "ordinary_zip_error":INVALID,
        "owner_scope_and_wrong_hash_denied":true,
        "owner_inspect":captured,"owner_delivery":delivered,"owner_remove":removed,
        "limits":["no renderer, physical picker/save or human confirmation",
            "review report/ACK and positive confirmation inputs were test fixtures; no model work was run",
            "no installed release used or modified"],
    })
}

#[test]
#[ignore = "opt-in Windows fixture: workspace artifact wrapper and prepared local PostgreSQL required"]
fn exact_03_generic_headless_distribution_through_isolated_owners() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let scratch = path_from_env("YICHEN_ARTIFACT_OUTPUT");
    let evidence = path_from_env("YICHEN_ARTIFACT_EVIDENCE");
    let managed = workspace.join(".tmp/managed-runs").canonicalize().unwrap();
    let run_dir = scratch.parent().unwrap();
    assert_eq!(run_dir.parent(), Some(managed.as_path()));
    assert_eq!(scratch, run_dir.join("scratch"));
    assert_eq!(evidence, run_dir.join("evidence"));
    let root = scratch.join("headless-03");
    fs::create_dir(&root).expect("new, exclusively owned root");
    let sample = fs::read(workspace.join(FIXTURES).join(SAMPLE)).expect("original supplied sample; do not regenerate");
    assert_eq!(digest(&sample), OUTER_SHA);
    let runtime = workspace.join("var/vendor/postgresql-17.10-windows-x86_64").canonicalize().expect("existing local PostgreSQL distribution");
    let cluster = root.join("pg");
    write_receipt(&evidence, "headless-03-start.json", &json!({
        "owner":"exact_03_generic_headless_distribution_through_isolated_owners",
        "scratch":root,"postgres_runtime":runtime,"outer_sha256":OUTER_SHA,
        "retention":"managed scratch only, recoverable from original sample and fixture; eligible after two days if closed",
    }));
    let credential = BootstrapCredential::from_secret(crate::ipc::random_hex(32).unwrap()).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster).unwrap().initialize(&credential).unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    let PostgresStartOutcome::Started { port } = manager.start().unwrap() else {
        panic!("fresh fixture must not attach to an existing server");
    };
    let pid = manager.snapshot().operating_system_pid.unwrap();
    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&workspace, &root, &manager, &sample)));
    assert_eq!(manager.stop(StopReason::ApplicationShutdown).unwrap(), PostgresStopOutcome::Stopped);
    assert!(!manager.owned_process_is_running().unwrap());
    assert!(!cluster.join("postmaster.pid").exists());
    assert_eq!(manager.snapshot().last_exit.as_ref().unwrap().cause, ExitCause::Clean);
    let mut report = checked.unwrap_or_else(|error| std::panic::resume_unwind(error));
    report["postgres"] = json!({"pid":pid,"loopback_port":port,"stopped_cleanly":true});
    write_receipt(&evidence, "headless-03-receipt.json", &report);
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
}

#[test]
#[ignore = "opt-in Windows fixture: managed scratch and local PostgreSQL required"]
fn s0417_pending_original_survives_postgres_restart_without_activation() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..").canonicalize().unwrap();
    let scratch = path_from_env("YICHEN_ARTIFACT_OUTPUT");
    let evidence = path_from_env("YICHEN_ARTIFACT_EVIDENCE");
    let run = scratch.parent().unwrap();
    assert_eq!(run.parent(), Some(workspace.join(".tmp/managed-runs").canonicalize().unwrap().as_path()));
    assert_eq!(scratch, run.join("scratch"));
    assert_eq!(evidence, run.join("evidence"));
    let root = scratch.join("s0417-pending-original");
    fs::create_dir(&root).unwrap();
    let sample = fs::read(workspace.join(FIXTURES).join(SAMPLE)).unwrap();
    assert_eq!(digest(&sample), OUTER_SHA);
    let (navigation, original) = checked_original(&sample).unwrap();
    assert_eq!(navigation.original_sha256, INNER_SHA);
    let scope = synthetic_scope(&root);
    let database_key = WorkspaceDatabaseKey::new(scope.profile.workspace_database_key()).unwrap();
    let target = DatabaseTarget::workspace(&database_key);
    let runtime = workspace.join("var/vendor/postgresql-17.10-windows-x86_64").canonicalize().unwrap();
    let cluster = root.join("pg");
    let credential = BootstrapCredential::from_secret(crate::ipc::random_hex(32).unwrap()).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster).unwrap().initialize(&credential).unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(matches!(manager.start().unwrap(), PostgresStartOutcome::Started { .. }));
        let first_pid = manager.snapshot().operating_system_pid.unwrap();
        let pending = {
            let catalog = manager.database_catalog().unwrap();
            catalog.ensure_workspace_database(&database_key).unwrap();
            catalog.apply_migrations(&target, &mod_store_migration_set().unwrap()).unwrap();
            let store = PostgresModStore::new(catalog.connect(&target).unwrap());
            let pending = stage_picked_archive(&store, &scope, &original).unwrap();
            assert_eq!(pending.status, Status::NeedsLlmReview);
            pending
        };
        assert_eq!(manager.stop(StopReason::ApplicationShutdown).unwrap(), PostgresStopOutcome::Stopped);
        assert!(!manager.owned_process_is_running().unwrap());
        assert!(!cluster.join("postmaster.pid").exists());
        assert!(matches!(manager.start().unwrap(), PostgresStartOutcome::Started { .. }));
        let second_pid = manager.snapshot().operating_system_pid.unwrap();

        let catalog = manager.database_catalog().unwrap();
        let host = CapturedInstallationHost {
            scope, original_store: Arc::new(PostgresModStore::new(catalog.connect(&target).unwrap())),
        };
        let mut request = ExportRequest {
            contract_version: 1,
            pending_id: pending.pending_id.clone(),
            expected_zip_sha256: "0".repeat(64),
        };
        assert_eq!(original_export(&host, &request).unwrap_err(), CHANGED);
        request.expected_zip_sha256 = INNER_SHA.to_owned();
        for other_person in [true, false] {
            let mut scope = host.scope.clone();
            if other_person {
                scope.native.owner_person_id = "b".repeat(64);
            } else {
                scope.native.personal_workspace_id = "0".repeat(32);
            }
            let foreign = CapturedInstallationHost { scope, original_store: Arc::clone(&host.original_store) };
            assert_eq!(original_export(&foreign, &request).unwrap_err(), "mod_store.component_runtime_owner_denied");
        }
        let (source, saved_zip) = original_export(&host, &request).unwrap();
        assert_eq!(saved_zip.as_ref(), original.as_slice());
        assert_eq!(codec::encode(source.clone(), &saved_zip).unwrap(), sample);
        let mut altered_source = source;
        altered_source.windows.push("not_deployed_by_original".into());
        let altered = codec::encode(altered_source, &saved_zip).unwrap();
        assert_eq!(codec::decode(&altered).unwrap().0.original_sha256, INNER_SHA);
        assert_eq!(checked_original(&altered).unwrap_err(), CHANGED);

        assert_eq!(host.original_store.list_pending().unwrap().records, vec![pending]);
        assert!(host.original_store.runtime_catalog_snapshot(&host.owner()).unwrap().heads.is_empty());
        let installed: i64 = catalog.connect(&target).unwrap()
            .query_one("SELECT count(*) FROM yichen_mod_store.installed_packages", &[]).unwrap().get(0);
        assert_eq!(installed, 0);
        (first_pid, second_pid)
    }));
    let stopped = manager.stop(StopReason::ApplicationShutdown);
    let (first_pid, second_pid) = result.unwrap_or_else(|error| std::panic::resume_unwind(error));
    assert_eq!(stopped.unwrap(), PostgresStopOutcome::Stopped);
    assert!(!manager.owned_process_is_running().unwrap());
    assert!(!cluster.join("postmaster.pid").exists());
    assert_eq!(manager.snapshot().last_exit.as_ref().unwrap().cause, ExitCause::Clean);
    write_receipt(&evidence, "s0417-pending-original.json", &json!({
        "postgres_first_pid":first_pid, "postgres_cold_pid":second_pid, "stopped_cleanly":true,
        "pending_status":"needs_llm_review", "inner_sha256":INNER_SHA, "outer_sha256":OUTER_SHA,
        "cold_byte_exact":true, "wrong_digest_denied":true, "foreign_person_denied":true,
        "foreign_workspace_denied":true, "forged_window_denied":true,
        "pending_count":1, "installed_count":0, "active_heads":0,
        "limits":["isolated synthetic database and owner, no installed predecessor",
            "no UI, review, ACK, loan, approval, registration or activation"],
    }));
}
