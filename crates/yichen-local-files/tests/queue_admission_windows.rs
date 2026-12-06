#![cfg(windows)]

use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};
use yichen_contracts::*;
use yichen_file_native::ConnectedRoot;
use yichen_local_files::*;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;

#[derive(Default)]
struct HeldAuthorization {
    gate: Mutex<(bool, bool)>,
    changed: Condvar,
}
impl LocalFileAuthorizationPort for HeldAuthorization {
    fn authorize(
        &self,
        actor: &TrustedFileActor,
        _: &FileAuthorizationTarget,
        _: ServerFileAction,
    ) -> Result<FileAuthorizationStamp, FileError> {
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        Ok(FileAuthorizationStamp { member_revision: 1 })
    }
    fn fenced_effect(
        &self,
        _: &TrustedFileActor,
        _: &[(
            FileAuthorizationTarget,
            ServerFileAction,
            FileAuthorizationStamp,
        )],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        let mut gate = self.gate.lock().expect("fixture gate");
        if gate.0 {
            gate.1 = true;
            self.changed.notify_all();
            while gate.0 {
                gate = self.changed.wait(gate).expect("fixture wait");
            }
        }
        drop(gate);
        effect()
    }
}
struct ReleaseGate(Arc<HeldAuthorization>);
impl Drop for ReleaseGate {
    fn drop(&mut self) {
        self.0.gate.lock().expect("release fixture gate").0 = false;
        self.0.changed.notify_all();
    }
}
fn random_hex() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("unique fixture");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn request(operation: &str, parent: &str, name: &str) -> LocalFileMutationRequest {
    LocalFileMutationRequest {
        operation_id: operation.into(),
        mutation: LocalFileMutation::CreateFile {
            parent_ref: parent.into(),
            name: name.into(),
        },
    }
}
fn accepted(manager: &LocalFileManager, owner: &TrustedFileActor, operation: &str) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(sequence) = manager
            .lookup_effect(owner, operation)
            .expect("accepted fixture query")
            .and_then(|receipt| receipt.accepted_sequence)
        {
            return sequence;
        }
        assert!(
            Instant::now() < deadline,
            "operation never reached durable admission"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "requires the prepared isolated PostgreSQL Windows runtime; only this exact fault fixture"]
fn admission_commit_disconnect_freezes_dispatch_and_recovers_unstarted_effects() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates")
        .parent()
        .expect("workspace")
        .canonicalize()
        .expect("workspace");
    let approved = workspace.join(".validation/local-file-management-20261005");
    fs::create_dir_all(&approved).expect("approved fixture directory");
    let approved = approved
        .canonicalize()
        .expect("approved absolute fixture directory");
    assert_eq!(
        approved,
        workspace.join(".validation/local-file-management-20261005")
    );
    let fixture = approved.join(format!("admission-{}", random_hex()));
    fs::create_dir(&fixture).expect("unique owned fixture");
    let fixture = fixture.canonicalize().expect("resolved owned fixture");
    assert_eq!(fixture.parent(), Some(approved.as_path()));
    println!("F2 admission fixture retained: {}", fixture.display());
    let files = fixture.join("files");
    fs::create_dir(&files).expect("synthetic file root");
    let files = files.canonicalize().expect("resolved synthetic root");
    assert_eq!(files.parent(), Some(fixture.as_path()));
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"))
            .canonicalize()
            .expect("prepared runtime");
    let cluster = fixture.join("cluster");
    let credential =
        BootstrapCredential::from_secret("f".repeat(64)).expect("synthetic credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("new isolated cluster");
    let mut postgres = PostgresProcessManager::new(&runtime, &cluster, credential)
        .expect("owned isolated runtime");
    postgres.start().expect("start only fixture cluster");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = postgres.database_catalog().expect("catalog");
        let key = WorkspaceDatabaseKey::new(random_hex()).expect("unique fixture database");
        let target = DatabaseTarget::workspace(&key);
        catalog
            .ensure_workspace_database(&key)
            .expect("fresh domain database");
        catalog
            .apply_migrations(
                &target,
                &local_files_migration_set().expect("domain migrations"),
            )
            .expect("isolated domain schema");
        let mut intent_client = catalog.connect(&target).expect("owned intent connection");
        let tag = format!("f2-admission-fixture-{}", random_hex());
        intent_client
            .query_one("SELECT set_config('application_name',$1,false)", &[&tag])
            .expect("unique fixture session tag");
        let identity = intent_client
            .query_one("SELECT pg_backend_pid(),current_database()", &[])
            .expect("exact owned backend identity");
        let pid: i32 = identity.get(0);
        let database: String = identity.get(1);
        let store = Arc::new(PostgresLocalFileStore::new(
            intent_client,
            catalog
                .connect(&target)
                .expect("independent effect connection"),
        ));
        let authorization = Arc::new(HeldAuthorization::default());
        let host = LocalFileHostBinding {
            owner_person_id: "fixture-owner".into(),
            personal_workspace_id: "fixture".into(),
            shared_server_workspace_id: None,
        };
        let manager = Arc::new(
            LocalFileManager::new(store, authorization.clone(), host.clone())
                .expect("real native owner lease"),
        );
        let owner = TrustedFileActor::LocalOwner {
            owner_id: "fixture-owner".into(),
            personal_workspace_id: "fixture".into(),
            device_id: "fixture-device".into(),
        };
        let source = ConnectedRoot {
            path: files.clone(),
            source: files.as_os_str().into(),
            label: "Admission fixture".into(),
            network: false,
        };
        manager
            .configure_root(
                &owner,
                "configure",
                "fixture-root",
                &source,
                false,
                None,
                false,
            )
            .expect("owned synthetic root");
        let parent = manager
            .enter_root(&owner, "fixture-root", 1)
            .expect("current actor-bound root");
        let mut evidence = catalog
            .connect(&target)
            .expect("independent evidence connection");
        // This deferred trigger executes inside COMMIT, not at INSERT. Only its
        // unique synthetic operation can wait on this fixture's advisory lock.
        evidence.batch_execute("CREATE FUNCTION yichen_local_files.fixture_admission_barrier() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id='admission-commit-disconnected' THEN PERFORM pg_advisory_xact_lock(728432346386); END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER fixture_admission_barrier AFTER INSERT ON yichen_local_files.effect_queue DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION yichen_local_files.fixture_admission_barrier();").expect("isolated COMMIT fault fixture");
        let mut barrier_client = catalog
            .connect(&target)
            .expect("own admission barrier connection");
        let mut barrier = barrier_client
            .transaction()
            .expect("own admission barrier transaction");
        barrier
            .query_one("SELECT pg_advisory_xact_lock(728432346386)", &[])
            .expect("hold this fixture's barrier");
        let first = request(
            "unstarted-running-turn",
            &parent.entry_ref,
            "unstarted-first.txt",
        );
        let second = request(
            "unstarted-queued-turn",
            &parent.entry_ref,
            "unstarted-second.txt",
        );
        let third = request(
            "admission-commit-disconnected",
            &parent.entry_ref,
            "unstarted-third.txt",
        );
        *authorization.gate.lock().expect("hold first effect turn") = (true, false);
        let release = ReleaseGate(authorization.clone());
        let first_job = {
            let manager = manager.clone();
            let owner = owner.clone();
            let request = first.clone();
            std::thread::spawn(move || manager.mutate(&owner, &request, 2))
        };
        let gate = authorization.gate.lock().expect("first effect handshake");
        let (gate, timeout) = authorization
            .changed
            .wait_timeout_while(gate, Duration::from_secs(10), |gate| !gate.1)
            .expect("bounded first effect handshake");
        assert!(!timeout.timed_out() && gate.1);
        drop(gate);
        let first_seq = accepted(&manager, &owner, &first.operation_id);
        let second_job = {
            let manager = manager.clone();
            let owner = owner.clone();
            let request = second.clone();
            std::thread::spawn(move || manager.mutate(&owner, &request, 2))
        };
        let second_seq = accepted(&manager, &owner, &second.operation_id);
        assert!(second_seq > first_seq);
        let third_job = {
            let manager = manager.clone();
            let owner = owner.clone();
            let request = third.clone();
            std::thread::spawn(move || manager.mutate(&owner, &request, 2))
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let rows = evidence.query("SELECT wait_event_type,wait_event FROM pg_stat_activity WHERE pid=$1 AND datname=$2 AND application_name=$3", &[&pid, &database, &tag]).expect("exact owned COMMIT wait evidence");
            assert_eq!(rows.len(), 1, "never terminate an unowned backend");
            if rows[0].get::<_, Option<String>>(0).as_deref() == Some("Lock")
                && rows[0].get::<_, Option<String>>(1).as_deref() == Some("advisory")
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "admission never reached its deferred COMMIT barrier"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let rows = evidence.query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE pid=$1 AND datname=$2 AND application_name=$3", &[&pid, &database, &tag]).expect("terminate only exact unique fixture backend");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].get::<_, bool>(0));
        barrier.rollback().expect("release own barrier");
        assert_eq!(
            third_job.join().expect("admission actually exited"),
            Err(FileError::IntakeUncertain)
        );
        assert_eq!(
            second_job
                .join()
                .expect("accepted waiter woke without dispatch"),
            Err(FileError::IntakeUncertain)
        );
        assert_eq!(
            manager.mutate(
                &owner,
                &request(
                    "new-intake-after-freeze",
                    &parent.entry_ref,
                    "never-admitted.txt"
                ),
                3
            ),
            Err(FileError::StorageUnavailable)
        );
        let competing = Arc::new(PostgresLocalFileStore::new(
            catalog.connect(&target).expect("competing intent"),
            catalog.connect(&target).expect("competing effect"),
        ));
        assert!(
            matches!(
                LocalFileManager::new(competing, authorization.clone(), host.clone()),
                Err(FileError::Conflict)
            ),
            "same-process new owner cannot bypass the still-live worker lease"
        );
        drop(release);
        assert_eq!(
            first_job.join().expect("running callback actually exited"),
            Err(FileError::EffectUncertain)
        );
        for name in [
            "unstarted-first.txt",
            "unstarted-second.txt",
            "unstarted-third.txt",
            "never-admitted.txt",
        ] {
            assert!(!files.join(name).exists());
        }
        let prepared: i64 = evidence.query_one("SELECT count(*) FROM yichen_local_files.effects WHERE operation_id IN ('unstarted-running-turn','unstarted-queued-turn','admission-commit-disconnected') AND state='prepared' AND receipt_json IS NULL", &[]).expect("unstarted durable evidence, not invented failed effects").get(0);
        assert_eq!(prepared, 3);
        drop(manager);
        let store = Arc::new(PostgresLocalFileStore::new(
            catalog.connect(&target).expect("recovery intent"),
            catalog.connect(&target).expect("recovery effect"),
        ));
        let recovered = LocalFileManager::new(store, authorization, host)
            .expect("fresh owner only after all callbacks exited");
        for (request, sequence) in [
            (&first, Some(first_seq)),
            (&second, Some(second_seq)),
            (&third, None),
        ] {
            let receipt = recovered
                .lookup_effect(&owner, &request.operation_id)
                .expect("original operation remains queryable")
                .expect("recovery receipt");
            assert_eq!(receipt.state, LocalFileEffectState::Rejected);
            assert_eq!(
                receipt.failure,
                Some(LocalFileEffectFailure::StaleReference)
            );
            assert_eq!(receipt.accepted_sequence, sequence);
            assert_eq!(
                recovered.mutate(&owner, request, 4),
                Err(FileError::StaleReference),
                "old process-bound references never silently resume"
            );
        }
        assert!(
            recovered
                .lookup_effect(&owner, "new-intake-after-freeze")
                .expect("unaccepted new call")
                .is_none()
        );
        let parent = recovered
            .enter_root(&owner, "fixture-root", 4)
            .expect("fresh current entity after recovery");
        recovered
            .mutate(
                &owner,
                &request(
                    "after-admission-recovery",
                    &parent.entry_ref,
                    "after-admission-recovery.txt",
                ),
                4,
            )
            .expect("new valid effect after ledger recovery");
        println!(
            "F2 admission COMMIT loss: accepted waiters woke uncertain; no native dispatch; live owner excluded takeover; accepted-unstarted terminated stale on recovery; fresh request proceeded"
        );
    }));
    postgres
        .stop(StopReason::UserRequest)
        .expect("always stop only our isolated cluster");
    if let Err(error) = outcome {
        std::panic::resume_unwind(error);
    }
}
