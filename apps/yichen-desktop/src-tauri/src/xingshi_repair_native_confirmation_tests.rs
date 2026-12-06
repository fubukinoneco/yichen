use super::*;
use std::sync::{Arc, Barrier};
use std::sync::atomic::Ordering;
use crate::governance_credentials::{self, fixture_store::{Lease, MemorySecrets}};
use yichen_contracts::{CommandOutcome, IdentityBackupConfirmRequest, IdentityCreateRequest, IdentityImportRequest};
use yichen_identity::{ExternalCoreAdminCredentialState, GovernanceCredentialHost, GovernanceCredentialStatus,
    GovernanceVoteDecision, ProtectedSecretStore, ReauthPurpose, ReauthReceiptRequest, SecretInput};
use yichen_runtime::{DataDirectory, DataRootLayout};
use yichen_xingshi_runtime::{OrganizerWriteLeaseRequest, BackupRequest, BusinessMutationRequest,
    ClaimPeriodDisposition, ClaimPeriodRequest, FinishStepRequest, FormalStepKind, FormalStepStatus,
    FormalTaskKind, StartStepRequest,
    FormalBusinessSaveRequest, FormalMemoryM01PageEntry, FormalMemoryM01PageRequest, OrganizerWriteScope,
    ReleaseOrganizerWriteLeaseRequest, UpsertFormalSettingsRequest, formal_business_save_candidate_sha256};

const PASSWORD: &str = "Synthetic R11 native login fixture passphrase";
const LEGACY_GOVERNANCE_PASSWORD: &str = "Synthetic independently rotated legacy verifier";

#[path = "xingshi_compound_repair_native_tests.rs"]
mod compound;

struct Fixture {
    app: tauri::App<tauri::Wry>,
    scope: crate::auth::AuthenticatedInterconnectScope,
    secrets: MemorySecrets,
    root: PathBuf,
    _lease: Lease,
}

fn command<T>(name: &str, payload: T) -> CommandEnvelope<T> {
    CommandEnvelope::new(ipc::fresh_trace().unwrap(), format!("r11-{}", ipc::random_hex(8).unwrap()), name, payload).unwrap()
}

impl Fixture {
    fn new() -> Self {
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
        let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("explicit synthetic PG runtime required"));
        assert_eq!(runtime.canonicalize().unwrap(), workspace.join("var/vendor/postgresql-17.10-windows-x86_64").canonicalize().unwrap());
        let root = workspace.join(".validation/r11-20261016").join(format!("native-login-{}", ipc::random_hex(16).unwrap()));
        std::fs::create_dir(&root).unwrap();
        println!("fresh synthetic native confirmation fixture retained: {}", root.display());
        let layout = DataRootLayout::initialize(&std::env::current_exe().unwrap(), Some(&root.join("data"))).unwrap();
        let secrets = MemorySecrets::default();
        let identity = DesktopIdentityState::new_with_secret_store_for_test(layout.clone(), "3".repeat(64), Box::new(secrets.clone()));
        let created = identity.handle_create(command(crate::auth::IDENTITY_CREATE_COMMAND, IdentityCreateRequest {
            account_name:"r11-native-confirmation".to_owned(), display_name:"Synthetic native confirmation".to_owned(),
            device_name:"Synthetic independently owned desktop".to_owned(), passphrase:PASSWORD.to_owned(),
        })).unwrap();
        assert!(matches!(created.outcome, CommandOutcome::Succeeded { .. }));
        let confirmed = identity.handle_confirm_backup(command(crate::auth::IDENTITY_CONFIRM_BACKUP_COMMAND, IdentityBackupConfirmRequest {})).unwrap();
        assert!(matches!(confirmed.outcome, CommandOutcome::Succeeded { .. }));
        let scope = identity.authenticated_interconnect_scope().unwrap().unwrap();
        let backend: Arc<dyn ProtectedSecretStore> = Arc::new(secrets.clone());
        let lease = Lease::install_for_app(&identity, backend).unwrap();
        let control = root.join("control");
        std::fs::create_dir(&control).unwrap();
        let app = tauri::Builder::<tauri::Wry>::default().any_thread()
            .manage(crate::DesktopModeState::new(&layout).unwrap())
            .manage(DesktopXingshiFormalState::new(control.join("formal")).unwrap())
            .manage(DesktopBeichenState::new(layout.clone()))
            .manage(DesktopPostgresState::new_with_runtime_and_secret_store_for_test(layout, runtime, Box::new(secrets.clone())))
            .manage(identity).manage(DesktopBackupReaderState::new(control.clone()))
            .manage(DesktopRepairState::new(control.join("proposals.sqlite3")))
            .build(tauri::test::mock_context::<tauri::Wry, _>(tauri::test::noop_assets())).unwrap();
        assert!(app.webview_windows().is_empty());
        let fixture = Self { app, scope, secrets, root, _lease:lease };
        fixture.app.state::<DesktopPostgresState>().activate_workspace(fixture.scope.profile.workspace_database_key()).unwrap();
        governance_credentials::ensure_native_installation_root(fixture.app.handle(), &fixture.scope.native.owner_person_id).unwrap();
        let postgres = fixture.app.state::<DesktopPostgresState>();
        let governance = postgres.governance().unwrap();
        assert!(!governance.beichen_core_status().unwrap().0);
        assert!(!governance.authorize_beichen_effect(HardPermission::SystemMaintenance).unwrap().allowed);
        // Bootstrap binds the native installation root, but never enables
        // Beichen's effects. The owner must use its existing password gate.
        let enabled = governance_credentials::governance_root_set_beichen_core_enabled(
            governance_credentials::GovernanceRootBeichenSwitchRequest {
                voter_person_id:fixture.actor(), password:PASSWORD.to_owned(), enabled:true,
                reason:"Enable maintenance only in this freshly owned synthetic fixture".to_owned(),
            }, fixture.app.state::<DesktopIdentityState>(), postgres.clone()).unwrap();
        assert_eq!(governance.beichen_core_status().unwrap(), (true, enabled.governance_revision));
        let permission = governance.authorize_beichen_effect(HardPermission::SystemMaintenance).unwrap();
        assert!(permission.allowed);
        assert_eq!(permission.governance_revision, enabled.governance_revision);
        // No sidecar is started by this fixture. Exercise the normal owner's
        // admission rather than manufacturing a RepairReady lifecycle.
        assert!(fixture.app.state::<crate::DesktopModeState>().personal_beichen_available().unwrap());
        assert!(!fixture.app.state::<DesktopBeichenState>()
            .local_repair_mode(&fixture.scope.native.owner_person_id).unwrap());
        external_access::require(fixture.app.handle(), &fixture.scope.native.owner_person_id,
            fixture.scope.profile.workspace_database_key()).unwrap().recheck(fixture.app.handle()).unwrap();
        fixture
    }
    fn actor(&self) -> String {
        governance_credentials::authenticated_core_admin_person_id(&self.app.state::<DesktopIdentityState>(),
            &self.app.state::<DesktopPostgresState>()).unwrap()
    }
    fn dispatch(&self, payload: Value) -> Value {
        let action = payload["action"].as_str().unwrap_or("<missing action>").to_owned();
        self.app.state::<DesktopRepairState>().dispatch(self.app.handle(), &self.scope.native.owner_person_id,
            &self.scope.native.personal_workspace_id, payload)
            .unwrap_or_else(|code| panic!("synthetic native repair action {action} failed: {code}"))
    }
    fn confirm(&self, proposal: &Value, password: &str) -> Result<Value, &'static str> {
        let mut request = ConfirmProposal { proposal_id:proposal["proposal_id"].as_str().unwrap().to_owned(),
            candidate_sha256:proposal["candidate_sha256"].as_str().unwrap().to_owned(),
            actor_person_id:Some(self.actor()), password:password.to_owned() };
        self.app.state::<DesktopRepairState>().confirm(self.app.handle(), &mut request)
    }
    fn legacy_verifier_still_independent(&self) {
        let records = self.app.state::<DesktopPostgresState>().governance().unwrap().list_external_core_admins().unwrap();
        let states = records.into_iter().map(|record| ExternalCoreAdminCredentialState::new(record.credential_record_id,
            record.person_id, record.credential_revision, GovernanceCredentialStatus::Ready).unwrap()).collect::<Vec<_>>();
        let host = GovernanceCredentialHost::load_or_create(Arc::new(self.secrets.clone()), states).unwrap();
        let request = ReauthReceiptRequest::new(self.actor(), "r11-legacy-unchanged", "a".repeat(64), ReauthPurpose::Vote,
            GovernanceVoteDecision::Yes, ipc::unix_time_ms().unwrap()).unwrap();
        assert!(host.verify_and_issue(&SecretInput::from_utf8(PASSWORD.to_owned()).unwrap(), &request).is_err());
        host.verify_and_issue(&SecretInput::from_utf8(LEGACY_GOVERNANCE_PASSWORD.to_owned()).unwrap(), &request).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.app.state::<DesktopXingshiFormalState>().shutdown();
        self.app.state::<DesktopBeichenState>().shutdown();
        self.app.state::<DesktopPostgresState>().shutdown();
    }
}

fn seed_memory(fixture: &Fixture) -> String {
    let postgres = fixture.app.state::<DesktopPostgresState>();
    let store = postgres.xingshi_formal().unwrap();
    let workspace = fixture.scope.profile.workspace_database_key().to_owned();
    let now = ipc::unix_time_ms().unwrap();
    store.upsert_settings(UpsertFormalSettingsRequest { workspace_id:workspace.clone(), enabled:false,
        timezone_name:"UTC".to_owned(), binding_profile_id:yichen_xingshi_runtime::XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
        expected_revision:None, now_unix_ms:now }).unwrap();
    let entry = FormalMemoryM01PageEntry { origin_m01_seq:1, information_id:"r11-native-source".to_owned(),
        final_hash:"a".repeat(64), journal_content_hash:"b".repeat(64), inline_snapshot:json!({
            "schema_name":"beichen.final_standard_information","schema_version":"1.0","information_id":"r11-native-source",
            "idempotency_key":"r11-native-source-v1","standardized_at":"2026-10-16T00:00:00Z",
            "final_hash":"a".repeat(64),"category":"human_message","direction":"inbound",
            "received_at":"2026-10-16T08:00:00+08:00","sent_at":null,"observed_at":null,"experience_order":1,
            "path":{"ingress_domain":"yichen_native","stable_endpoint":"beichen-global","activity_scope":"r11-synthetic"},
            "actor":{"kind":"human","channel_account_id":"r11-source","display_name_snapshot":"Synthetic source"},
            "target":{"kind":"direct_session","target_id":"r11-target","thread_id":"r11-thread"},
            "audience":{"visibility":"direct","channel_account_ids":["r11-source"]},
            "content":[{"kind":"text","part_id":"part-1","text":"Synthetic original memory for native confirmation."}],
            "relations":[],"identity":{"status":"resolved","revision":"identity-v1","canonical_subject_id":"r11-source",
                "evidence":[{"provider":"fixture","evidence_id":"r11-identity"}]},
            "governance":{"status":"resolved","revision":"governance-v1","administrative_identity":true,
                "evidence":[{"provider":"fixture","evidence_id":"r11-governance"}]},
            "completeness":{"status":"complete","reasons":[]},"runtime":{"run_id":"r11-source-run"},
            "source_proof":{"adapter":"native","connector_id":"desktop","external_message_id":"r11-source-message",
                "protocol":"yichen-native","normalization_version":"r11-fixture-v1"},
            "raw_evidence":{"status":"durable","sha256":"c".repeat(64),"reference":"r11-raw-evidence"},"source_revision":"r11-source-v1"
        }) };
    compound::validate_synthetic_final_information(&entry.inline_snapshot);
    store.acquire_organizer_write_lease(OrganizerWriteLeaseRequest { workspace_id:workspace.clone(), lease_id:"r11-ingest".to_owned(),
        holder_id:"r11-fixture".to_owned(), scope:OrganizerWriteScope::FormalMemory, lease_duration_ms:30_000, now_unix_ms:now }).unwrap().unwrap();
    let ingested = store.ingest_formal_memory_page(FormalMemoryM01PageRequest { workspace_id:workspace.clone(), write_lease_id:"r11-ingest".to_owned(),
        source_cursor:0, next_source_cursor:1, source_high_watermark:1, entries:vec![entry], ingested_at_unix_ms:now }).unwrap();
    store.release_organizer_write_lease(ReleaseOrganizerWriteLeaseRequest { workspace_id:workspace,
        lease_id:"r11-ingest".to_owned(), holder_id:"r11-fixture".to_owned(), released_at_unix_ms:now+1 }).unwrap();
    ingested.canonical_memory_ids[0].clone()
}

#[test]
#[ignore = "fresh owned Windows AppHandle/PostgreSQL fixture and real formal-password crypto; no model or sidecar"]
fn native_login_confirmation_real_pg_all_repair_kinds_and_legacy_verifier() {
    let fixture = Fixture::new();
    let identity = fixture.app.state::<DesktopIdentityState>();
    let postgres = fixture.app.state::<DesktopPostgresState>();
    let actor = fixture.actor();
    assert_ne!(actor, fixture.scope.native.owner_person_id, "the fixture must expose formal-person/governance-PID mapping");
    governance_credentials::governance_credential_rotate(governance_credentials::GovernanceCredentialPasswordRequest {
        voter_person_id:actor.clone(), password:LEGACY_GOVERNANCE_PASSWORD.to_owned(),
    }, identity.clone(), postgres.clone()).unwrap();
    fixture.legacy_verifier_still_independent();

    let now = ipc::unix_time_ms().unwrap();
    let save = FormalBusinessSaveRequest { workspace_id:fixture.scope.profile.workspace_database_key().to_owned(),
        actor_person_id:actor.clone(), mutation_id:"r11-seed-event".to_owned(), now_unix_ms:now,
        mutation:BusinessMutationRequest { dataset:"event_records".to_owned(), action:"create".to_owned(), record_id:None,
            person_id:None, expected_revision:None, expected_modified_at_unix_ms:None,
            payload:Some(json!({"summary":"Synthetic T0 original event","occurred_week":"2026-W42"})),
            reason:"Synthetic native confirmation seed".to_owned(), source_refs:vec!["acceptance:r11-native-event".to_owned()] } };
    let hash = formal_business_save_candidate_sha256(&save).unwrap();
    let reauth = governance_credentials::issue_formal_business_save_reauth(&identity, &postgres, &actor, PASSWORD.to_owned(),
        format!("bizsave:{}", &hash[..32]), hash, now).unwrap();
    let seeded = postgres.xingshi_formal().unwrap().save_business_with_reauth(&save, &reauth).unwrap();
    assert_eq!(serde_json::to_value(&seeded.authentication_source).unwrap()["kind"], "native_identity_login_v1");
    let event_id = seeded.receipt.record_id;
    let notebook = governance_credentials::issue_formal_notebook_save_reauth(&identity, &postgres, &actor, PASSWORD.to_owned(),
        "notebooksave:r11".to_owned(), "d".repeat(64), ipc::unix_time_ms().unwrap()).unwrap();
    assert_eq!(notebook.actor_person_id, actor);
    let mode = governance_credentials::issue_work_mode_switch_reauth(&identity, &postgres, &fixture.scope.native.owner_person_id,
        PASSWORD.to_owned(), "workmodeswitch:r11".to_owned(), "e".repeat(64), ipc::unix_time_ms().unwrap()).unwrap();
    assert_eq!(mode.actor_person_id, fixture.scope.native.owner_person_id);
    assert!(governance_credentials::issue_work_mode_switch_reauth(&identity, &postgres, "foreign-person", PASSWORD.to_owned(),
        "workmodeswitch:r11".to_owned(), "e".repeat(64), ipc::unix_time_ms().unwrap()).is_err());

    let memory_id = seed_memory(&fixture);
    let backup_now = ipc::unix_time_ms().unwrap();
    let store = postgres.xingshi_formal().unwrap();
    let claimed = store.claim_period(ClaimPeriodRequest {
        run_id:"r11-confirmation-capture".to_owned(), job_id:"r11-confirmation-backup-job".to_owned(),
        workspace_id:fixture.scope.profile.workspace_database_key().to_owned(), task_kind:FormalTaskKind::MonthlyBackup,
        period_key:"2026-10".to_owned(), trigger_kind:"manual".to_owned(), timezone_name:"UTC".to_owned(),
        window_start_unix_ms:backup_now, window_end_exclusive_unix_ms:backup_now+1,
        graph_id:"r11-native-confirmation-backup".to_owned(), graph_hash:"1".repeat(64), binding_version:1,
        prompt_bundle_hash:"2".repeat(64), output_contract_version:1,
        route:json!({"channel_id":"fixture","model_id":"no-model","generation":1}), source_selection:None,
        supersession_kind:None, supersedes_run_id:None, source_fingerprint_sha256:None, now_unix_ms:backup_now,
    }).unwrap();
    assert_eq!(claimed.disposition, ClaimPeriodDisposition::Claimed);
    store.start_step(StartStepRequest { run_id:claimed.run.run_id.clone(), step_id:"01-preflight".to_owned(),
        step_kind:FormalStepKind::Preflight, attempt:1, input_sha256:"3".repeat(64), input_artifact_refs:vec![],
        now_unix_ms:backup_now+1 }).unwrap();
    store.finish_step(FinishStepRequest { run_id:claimed.run.run_id.clone(), step_id:"01-preflight".to_owned(), attempt:1,
        input_sha256:"3".repeat(64), status:FormalStepStatus::Completed, output_sha256:Some("4".repeat(64)),
        output_artifact_ref:Some("r11-backup-preflight".to_owned()), beichen_run_id:None, error_code:None,
        now_unix_ms:backup_now+2 }).unwrap();
    store.start_step(StartStepRequest { run_id:claimed.run.run_id.clone(), step_id:"02-backup".to_owned(),
        step_kind:FormalStepKind::Backup, attempt:1, input_sha256:"5".repeat(64), input_artifact_refs:vec![],
        now_unix_ms:backup_now+3 }).unwrap();
    postgres.with_active_xingshi_formal_backup(fixture.scope.profile.workspace_database_key(), |backup| backup.create_backup(BackupRequest {
        backup_id:"r11-confirmation-original".to_owned(), run_id:claimed.run.run_id.clone(),
        workspace_id:claimed.run.workspace_id.clone(), period_key:claimed.run.period_key.clone(), created_at_unix_ms:backup_now+4,
    })).unwrap().unwrap();
    let (mut inspect, _) = postgres.connect_xingshi_migration_clients_for_scope(&fixture.scope).unwrap();
    inspect.execute("UPDATE yichen_xingshi.event_records SET summary='Synthetic T1 owned damaged event',revision=revision+1 WHERE workspace_id=$1 AND record_id=$2",
        &[&fixture.scope.profile.workspace_database_key(), &event_id]).unwrap();
    let key = json!({"workspace_id":fixture.scope.profile.workspace_database_key(),"record_id":event_id});
    let current = fixture.dispatch(json!({"action":"current_row","table_name":"event_records","target_key":key}));
    let restore = fixture.dispatch(json!({"action":"restore_propose","source":{"kind":"registered_backup","backup_id":"r11-confirmation-original"},
        "table_name":"event_records","target_key":key,"expected_current":current["expected_current"],"reason":"Repair owned synthetic damage"}));
    let target = postgres.xingshi_formal().unwrap().formal_memory_maintenance_target(fixture.scope.profile.workspace_database_key(), &memory_id).unwrap();
    let maintenance = fixture.dispatch(json!({"action":"maintenance_propose","canonical_memory_id":memory_id,"expected_revision":target.revision,
        "maintenance_action":"tombstone","zones":null,"reason":"Synthetic explicit maintenance","source_refs":[]}));
    inspect.batch_execute("DROP INDEX yichen_xingshi.xingshi_row_restore_receipts_workspace_idx").unwrap();
    let inspection = fixture.dispatch(json!({"action":"inspect_structure","structure_id":ROW_RESTORE_RECEIPTS_WORKSPACE_INDEX}));
    let structure = fixture.dispatch(json!({"action":"structure_propose","structure_id":ROW_RESTORE_RECEIPTS_WORKSPACE_INDEX,
        "expected_inspection_sha256":inspection["inspection_sha256"],"reason":"Restore only owned registered index"}));
    let repair = fixture.app.state::<DesktopRepairState>();
    for proposal in [&maintenance, &restore, &structure] {
        for password in ["incorrect synthetic password", "", LEGACY_GOVERNANCE_PASSWORD] {
            assert_eq!(fixture.confirm(proposal, password), Err("xingshi.repair.reauthentication_failed"));
            assert_eq!(repair.proposal_status(fixture.app.handle(), proposal["proposal_id"].as_str().unwrap()).unwrap()["status"], "awaiting_confirmation");
            assert_eq!(repair.owner_effect_calls.load(Ordering::SeqCst), 0, "wrong/empty password must make zero owner calls for every repair kind");
        }
        let mut changed_payload = repair.load(fixture.app.handle(), proposal["proposal_id"].as_str().unwrap(), false).unwrap();
        if changed_payload.kind == "maintenance" {
            changed_payload.payload["owner_request"]["reason"] = json!("changed after confirmation freeze");
        } else {
            changed_payload.payload["reason"] = json!("changed after confirmation freeze");
        }
        assert_eq!(validate_frozen_candidate(&changed_payload), Err("xingshi.repair.candidate_changed"));
    }
    let mut changed = ConfirmProposal { proposal_id:restore["proposal_id"].as_str().unwrap().to_owned(), candidate_sha256:"f".repeat(64),
        actor_person_id:Some(actor.clone()), password:PASSWORD.to_owned() };
    assert_eq!(repair.confirm(fixture.app.handle(), &mut changed), Err("xingshi.repair.candidate_changed"));
    for field in ["authentication_source", "proof", "approved"] {
        let mut browser = json!({"proposal_id":restore["proposal_id"],"candidate_sha256":restore["candidate_sha256"],"password":PASSWORD});
        browser[field] = json!(true);
        assert!(serde_json::from_value::<ConfirmProposal>(browser).is_err());
    }

    let barrier = Arc::new(Barrier::new(3));
    let threads = (0..2).map(|_| {
        let app = fixture.app.handle().clone(); let proposal = restore.clone(); let actor = actor.clone(); let barrier = barrier.clone();
        std::thread::spawn(move || { barrier.wait();
            let mut request = ConfirmProposal { proposal_id:proposal["proposal_id"].as_str().unwrap().to_owned(),
                candidate_sha256:proposal["candidate_sha256"].as_str().unwrap().to_owned(), actor_person_id:Some(actor), password:PASSWORD.to_owned() };
            app.state::<DesktopRepairState>().confirm(&app, &mut request)
        })
    }).collect::<Vec<_>>();
    barrier.wait();
    let outcomes = threads.into_iter().map(|thread| thread.join().unwrap()).collect::<Vec<_>>();
    assert!(outcomes.iter().any(|outcome| outcome.as_ref().is_ok_and(|value| value["status"] == "completed")), "{outcomes:?}");
    assert_eq!(repair.owner_effect_calls.load(Ordering::SeqCst), 1, "one candidate, at most one owner effect");
    let restored = repair.proposal_status(fixture.app.handle(), restore["proposal_id"].as_str().unwrap()).unwrap();
    assert_eq!(restored["receipt"]["authentication_source"]["kind"], "native_identity_login_v1");
    let attempt = restore["restore_attempt_id"].as_str().unwrap();
    assert_eq!(inspect.query_one("SELECT count(*) FROM yichen_xingshi.row_restore_receipts WHERE restore_attempt_id=$1", &[&attempt]).unwrap().get::<_,i64>(0), 1);
    repair.with_store(|store| { store.execute("UPDATE repair_proposals SET state='unknown',receipt_json=NULL,payload_json=NULL WHERE proposal_id=?1",
        [restore["proposal_id"].as_str().unwrap()]).unwrap(); Ok(()) }).unwrap();
    let recovered = fixture.confirm(&restore, "").unwrap();
    assert_eq!(recovered["restore_attempt_id"], restore["restore_attempt_id"]);
    assert_eq!(recovered["receipt"]["disposition"], "existing");
    let mut expected_receipt = restored["receipt"].clone();
    assert_eq!(expected_receipt["disposition"], "restored");
    // The owner's status lookup changes only its operation disposition.
    expected_receipt["disposition"] = json!("existing");
    assert_eq!(recovered["receipt"], expected_receipt);
    assert_eq!(repair.owner_effect_calls.load(Ordering::SeqCst), 1, "unknown recovery is status-only");
    assert_eq!(fixture.confirm(&structure, PASSWORD).unwrap()["status"], "completed");
    let maintained = fixture.confirm(&maintenance, PASSWORD).unwrap();
    assert_eq!(maintained["status"], "completed");
    assert_eq!(maintained["receipt"]["authentication_source"]["kind"], "native_identity_login_v1");
    assert_eq!(repair.owner_effect_calls.load(Ordering::SeqCst), 3);
    assert_eq!(inspect.query_one("SELECT summary FROM yichen_xingshi.event_records WHERE workspace_id=$1 AND record_id=$2",
        &[&fixture.scope.profile.workspace_database_key(), &event_id]).unwrap().get::<_,String>(0), "Synthetic T0 original event");
    fixture.legacy_verifier_still_independent();

    for import_same_person in [false, true] {
        let layout = DataRootLayout::initialize(&std::env::current_exe().unwrap(), Some(&fixture.root.join(if import_same_person {"foreign-device"} else {"foreign-person"}))).unwrap();
        let foreign = DesktopIdentityState::new_with_secret_store_for_test(layout, "4".repeat(64), Box::new(MemorySecrets::default()));
        if import_same_person {
            let imported = foreign.handle_import(command(crate::auth::IDENTITY_IMPORT_COMMAND, IdentityImportRequest {
                source_package_path:fixture.scope.profile.paths().identity_directory().join("formal.yid").to_string_lossy().into_owned(),
                account_name:fixture.scope.native.account_name.clone(), device_name:"Foreign independent device".to_owned(), passphrase:PASSWORD.to_owned(),
            })).unwrap();
            assert!(matches!(imported.outcome, CommandOutcome::Succeeded { .. }));
            assert_eq!(foreign.authenticated_person_id().unwrap().as_deref(), Some(fixture.scope.native.owner_person_id.as_str()));
        } else {
            let created = foreign.handle_create(command(crate::auth::IDENTITY_CREATE_COMMAND, IdentityCreateRequest {
                account_name:"foreign-synthetic".to_owned(), display_name:"Foreign synthetic".to_owned(), device_name:"Foreign desktop".to_owned(), passphrase:PASSWORD.to_owned(),
            })).unwrap();
            assert!(matches!(created.outcome, CommandOutcome::Succeeded { .. }));
            foreign.handle_confirm_backup(command(crate::auth::IDENTITY_CONFIRM_BACKUP_COMMAND, IdentityBackupConfirmRequest {})).unwrap();
        }
        assert!(governance_credentials::issue_formal_business_save_reauth(&foreign, &postgres, &actor, PASSWORD.to_owned(),
            "bizsave:foreign".to_owned(), "a".repeat(64), ipc::unix_time_ms().unwrap()).is_err());
    }
    assert_eq!(repair.owner_effect_calls.load(Ordering::SeqCst), 3);
    println!("R11 native confirmation: all three wrong/empty zero effects; concurrent restore one effect; original unknown attempt status-only; login source and rotated verifier remain separate");
}
