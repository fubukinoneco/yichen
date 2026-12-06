//! Opt-in PostgreSQL evidence for the credential-retirement read boundary.
//! The fixture uses only its own temporary cluster and public synthetic records.
//! Its writer transactions reproduce the singleton lock held by all four
//! production credential writers; no OS credential backend is used.

use std::fs;
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use postgres::Client;
use serde_json::Value;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    PostgresStopOutcome, WorkspaceDatabaseKey,
};
use yichen_runtime::{ExitCause, ProcessPhase, StopReason};
use yichen_xingshi_runtime::{
    BEICHEN_NATIVE_STABLE_ENDPOINT, BindNativePrincipalRequest, BootstrapInstallationRootRequest, ExternalCoreAdminRecord,
    PostgresGovernanceStore, RuntimeIdentityResolveRequest, YICHEN_NATIVE_INGRESS_DOMAIN,
    XingshiFormalError, XingshiFormalErrorKind, beichen_governance_migration_set,
    xingshi_formal_migration_set,
};

type SnapshotResult = Result<Vec<ExternalCoreAdminRecord>, XingshiFormalError>;
const WORKSPACE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates one isolated PostgreSQL cluster"]
fn locked_sequence_publication_orders_real_core_revocation_and_protects_native_identity_rows() {
    let fixture = Fixture::new();
    let root = "PID_SNAPSHOT_ROOT";
    let native = "f".repeat(64);
    let setup = PostgresGovernanceStore::new(fixture.connect());
    let mut mutations = fixture.connect();
    let relationship: i64 = mutations.query_one("SELECT revision FROM yichen_xingshi.relationship_records
        WHERE workspace_id=$1 AND person_id=$2", &[&WORKSPACE, &root]).unwrap().get(0);
    let (_, revision) = setup.beichen_core_status().unwrap();
    setup.bind_native_principal(&BindNativePrincipalRequest {
        actor_person_id: root.to_owned(), workspace_id: WORKSPACE.to_owned(), target_person_id: root.to_owned(),
        native_principal_id: native.clone(), expected_relationship_revision: relationship.try_into().unwrap(),
        expected_governance_revision: revision,
    }).expect("original native root binding");
    setup.set_beichen_core_enabled_override(root, true, "fixture enable").unwrap();
    let request = RuntimeIdentityResolveRequest {
        workspace_id: WORKSPACE.to_owned(), ingress_domain: YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
        stable_endpoint: BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(), channel_account_id: native,
    };
    let guard_store = PostgresGovernanceStore::new(fixture.connect());
    let revoke_store = PostgresGovernanceStore::new(fixture.connect());
    thread::scope(|scope| {
        let (entered, ready) = mpsc::channel();
        let (complete, finish) = mpsc::channel();
        let lookup = &request;
        let publication = scope.spawn(move || {
            guard_store.with_sequence_revision_authority(lookup, true, |stamp| {
                assert_eq!(stamp.kind, "beichen");
                entered.send(()).unwrap();
                finish.recv_timeout(Duration::from_secs(2)).unwrap();
            }).unwrap();
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut competing = mutations.transaction().unwrap();
        competing.batch_execute("SET LOCAL lock_timeout='80ms'").unwrap();
        let error = competing.execute("UPDATE beichen_governance.governance_state
            SET beichen_core_enabled=false WHERE singleton", &[]).expect_err("software revocation row not fenced");
        assert_eq!(error.code(), Some(&postgres::error::SqlState::LOCK_NOT_AVAILABLE));
        competing.rollback().unwrap();
        let (settled, observe) = mpsc::channel();
        let revoke = scope.spawn(move || settled.send(revoke_store.set_beichen_core_enabled_override(root, false, "fixture revoke")).unwrap());
        assert!(observe.recv_timeout(Duration::from_millis(75)).is_err(), "revocation cannot commit inside publication");
        complete.send(()).unwrap();
        publication.join().unwrap();
        assert!(observe.recv_timeout(Duration::from_secs(2)).unwrap().is_ok());
        revoke.join().unwrap();
    });
    assert!(setup.with_sequence_revision_authority(&request, true, |_| panic!("disabled software admitted")).is_err());
    let original = setup.with_sequence_revision_authority(&request, false, |stamp| {
        assert_eq!(stamp.principal_id, root);
        for sql in [
            "UPDATE yichen_xingshi.relationship_account_bindings SET account_value=account_value WHERE person_id=$1",
            "UPDATE yichen_xingshi.relationship_records SET revision=revision WHERE person_id=$1",
            "UPDATE yichen_xingshi.relationship_person_identity_registry SET lifecycle_status=lifecycle_status WHERE person_id=$1",
            "UPDATE beichen_governance.external_core_admins SET credential_state=credential_state WHERE person_id=$1",
        ] {
            let mut competing = mutations.transaction().unwrap();
            competing.batch_execute("SET LOCAL lock_timeout='80ms'").unwrap();
            let error = competing.execute(sql, &[&root]).expect_err("unfenced identity or credential writer");
            assert_eq!(error.code(), Some(&postgres::error::SqlState::LOCK_NOT_AVAILABLE));
            competing.rollback().unwrap();
        }
        stamp
    }).unwrap();
    let old_index: Value = mutations.query_one("SELECT channel_identity_index_json
        FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND person_id=$2", &[&WORKSPACE, &root])
        .unwrap().get(0);
    mutations.execute("UPDATE yichen_xingshi.relationship_records
        SET channel_identity_index_json=jsonb_build_object('sequence_fixture_unbound', 'not-the-native-principal')
        WHERE workspace_id=$1 AND person_id=$2", &[&WORKSPACE, &root]).unwrap();
    assert!(setup.with_sequence_revision_authority(&request, false, |_| panic!("missing active identity admitted")).is_err());
    mutations.execute("UPDATE yichen_xingshi.relationship_records SET channel_identity_index_json=$3
        WHERE workspace_id=$1 AND person_id=$2", &[&WORKSPACE, &root, &old_index]).unwrap();
    let restored = setup.with_sequence_revision_authority(&request, false, |stamp| stamp).unwrap();
    assert_eq!(original.governance_revision, restored.governance_revision);
    assert_eq!(original.record_revision, restored.record_revision);
    assert_eq!(original.credential_revision, restored.credential_revision);
    assert_ne!(original.authority_sha256, restored.authority_sha256, "old grant cannot return after a same-revision repair");
    let missing = RuntimeIdentityResolveRequest { channel_account_id: "b".repeat(64), ..request };
    assert!(setup.with_sequence_revision_authority(&missing, false, |_| panic!("missing identity admitted")).is_err());
    fixture.close();
}

struct Fixture {
    parent: PathBuf,
    root: PathBuf,
    manager: PostgresProcessManager,
    target: DatabaseTarget,
    shutdown_succeeded: Option<bool>,
    cleaned: bool,
}

impl Fixture {
    fn new() -> Self {
        let runtime = PathBuf::from(
            std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared PostgreSQL runtime"),
        )
        .canonicalize()
        .expect("canonical PostgreSQL runtime");
        let parent = std::env::temp_dir()
            .canonicalize()
            .expect("temporary parent");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = parent.join(format!(
            "yichen-governance-retirement-snapshot-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&root).expect("new isolated fixture root");
        let root = root.canonicalize().expect("canonical fixture root");
        eprintln!(
            "governance_retirement_snapshot_fixture root={} phase=created",
            root.display()
        );
        let credential =
            BootstrapCredential::from_secret("r".repeat(64)).expect("synthetic cluster credential");
        PostgresClusterInitializer::new(&runtime, root.join("cluster"))
            .expect("cluster initializer")
            .initialize(&credential)
            .expect("initialize isolated cluster");
        let manager = PostgresProcessManager::new(&runtime, root.join("cluster"), credential)
            .expect("cluster manager");
        let key = WorkspaceDatabaseKey::new(WORKSPACE).expect("fixture database key");
        let target = DatabaseTarget::workspace(&key);
        // Own shutdown before starting PostgreSQL or performing fallible fixture setup.
        let mut fixture = Self {
            parent,
            root,
            manager,
            target,
            shutdown_succeeded: None,
            cleaned: false,
        };
        fixture.manager.start().expect("start isolated cluster");
        eprintln!(
            "governance_retirement_snapshot_fixture root={} phase=started pid={:?} port={:?}",
            fixture.root.display(),
            fixture.manager.snapshot().operating_system_pid,
            fixture.manager.port()
        );
        let catalog = fixture
            .manager
            .database_catalog()
            .expect("database catalog");
        catalog
            .ensure_workspace_database(&key)
            .expect("fixture database");
        for migrations in [
            xingshi_formal_migration_set().expect("formal migrations"),
            beichen_governance_migration_set().expect("governance migrations"),
        ] {
            catalog
                .apply_migrations(&fixture.target, &migrations)
                .expect("fixture migrations");
        }
        let governance = PostgresGovernanceStore::new(
            catalog
                .connect(&fixture.target)
                .expect("bootstrap connection"),
        );
        governance
            .bind_installation_root_and_bootstrap(&BootstrapInstallationRootRequest {
                yichen_identity_id: "a".repeat(64),
                workspace_id: WORKSPACE.to_owned(),
                person_id: "PID_SNAPSHOT_ROOT".to_owned(),
                account_name: "snapshot-fixture".to_owned(),
                display_name: "Snapshot Fixture".to_owned(),
                credential_record_id: format!("gcred{}", "0".repeat(32)),
                credential_revision: 1,
                expected_governance_revision: 1,
            })
            .expect("original installation and workspace bootstrap");
        fixture
    }

    fn connect(&self) -> Client {
        self.manager
            .database_catalog()
            .expect("fixture catalog")
            .connect(&self.target)
            .expect("fixture connection")
    }

    fn stop_owned_cluster(&mut self) -> bool {
        if let Some(stopped) = self.shutdown_succeeded {
            return stopped;
        }
        let process_id = self.manager.snapshot().operating_system_pid;
        let port = self.manager.port();
        let outcome = self.manager.stop(StopReason::ApplicationShutdown);
        let port_closed = port.is_some_and(|port| {
            TcpStream::connect_timeout(
                &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
                Duration::from_millis(300),
            )
            .is_err()
        });
        let owned_alive_after = self.manager.owned_process_is_running();
        let snapshot = self.manager.snapshot();
        let normal_stop = matches!(outcome, Ok(PostgresStopOutcome::Stopped))
            && snapshot.phase == ProcessPhase::Stopped
            && snapshot.validate().is_ok()
            && snapshot
                .last_exit
                .as_ref()
                .is_some_and(|exit| exit.cause == ExitCause::Clean)
            && matches!(owned_alive_after, Ok(false))
            && port_closed;
        eprintln!(
            "governance_retirement_snapshot_stop root={} pid={process_id:?} port={port:?} outcome={:?} error_kind={:?} phase={:?} last_exit={:?} owned_alive_after={owned_alive_after:?} port_closed={port_closed} normal_stop={normal_stop}",
            self.root.display(),
            outcome.as_ref().ok(),
            outcome.as_ref().err().map(|error| error.kind()),
            snapshot.phase,
            snapshot.last_exit,
        );
        self.shutdown_succeeded = Some(normal_stop);
        normal_stop
    }

    fn close(mut self) {
        assert!(self.stop_owned_cluster(), "normal owned-cluster shutdown");
        assert_eq!(self.root.parent(), Some(self.parent.as_path()));
        assert!(
            self.root
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("yichen-governance-retirement-snapshot-"))
        );
        assert_eq!(
            self.root.canonicalize().expect("unchanged fixture root"),
            self.root
        );
        let metadata = fs::symlink_metadata(&self.root).expect("owned fixture metadata");
        assert!(metadata.is_dir() && !metadata.file_type().is_symlink());
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            assert_eq!(
                metadata.file_attributes() & 0x400,
                0,
                "no reparse fixture root"
            );
        }
        fs::remove_dir_all(&self.root).expect("remove only the owned stopped fixture");
        self.cleaned = true;
        eprintln!(
            "governance_retirement_snapshot_cleanup root={} removed=true",
            self.root.display()
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        let normal_stop = self.stop_owned_cluster();
        // Failed or incomplete tests retain their exact owned root, even after a clean stop.
        eprintln!(
            "governance_retirement_snapshot_cleanup root={} removed=false retained=true panicking={} normal_stop={normal_stop}",
            self.root.display(),
            thread::panicking()
        );
    }
}

fn public_rows(client: &mut Client) -> Vec<Value> {
    client
        .query(
            "SELECT to_jsonb(core) AS payload FROM beichen_governance.external_core_admins AS core
         ORDER BY core.person_id",
            &[],
        )
        .expect("public fixture rows")
        .iter()
        .map(|row| row.get("payload"))
        .collect()
}

fn await_snapshot_lock(client: &mut Client, backend_pid: i32, result: &Receiver<SnapshotResult>) {
    let started = Instant::now();
    loop {
        match result.try_recv() {
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => panic!("snapshot worker disconnected"),
            Ok(_) => panic!("snapshot returned while the original writer was still uncommitted"),
        }
        let waiting: bool = client
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
             WHERE pid=$1 AND wait_event_type='Lock') AS waiting",
                &[&backend_pid],
            )
            .expect("observe only the fixture snapshot backend")
            .get("waiting");
        if waiting {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "snapshot lock wait was not observed before its 500ms lock timeout"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates one isolated PostgreSQL cluster"]
fn retirement_snapshot_waits_for_the_original_writer_and_never_reports_errors_as_absence() {
    let fixture = Fixture::new();
    let expected = fixture.target.database_name().to_owned();
    let mut writer = fixture.connect();
    let mut inspect = fixture.connect();
    let baseline = public_rows(&mut inspect);
    assert_eq!(baseline.len(), 1, "one original bootstrapped root");

    let mut original = writer.transaction().expect("original writer transaction");
    original
        .query_one(
            "SELECT revision FROM beichen_governance.governance_state WHERE singleton FOR UPDATE",
            &[],
        )
        .expect("original governance writer lock");
    let credential_id = format!("gcred{}", "1".repeat(32));
    original
        .execute(
            "INSERT INTO beichen_governance.external_core_admins (
             identity_person_id, person_id, status, credential_state, credential_record_id,
             credential_revision, record_revision, created_at, updated_at
         ) VALUES ($1, 'PID_SNAPSHOT_COMMIT', 'pending', 'ready', $2, 1, 1, now(), now())",
            &[&"b".repeat(64), &credential_id],
        )
        .expect("uncommitted public credential owner");
    assert_eq!(
        public_rows(&mut inspect),
        baseline,
        "an ordinary SELECT still cannot see the pending credential owner"
    );

    let mut reader = fixture.connect();
    reader
        .batch_execute("SET default_transaction_isolation='repeatable read'")
        .expect("hostile inherited default isolation");
    let reader_pid: i32 = reader
        .query_one("SELECT pg_backend_pid()", &[])
        .expect("snapshot backend")
        .get(0);
    let store = PostgresGovernanceStore::new(reader);
    thread::scope(|scope| {
        let (sender, result) = mpsc::channel();
        let expected = expected.clone();
        let worker = scope.spawn(move || {
            sender
                .send(store.credential_retirement_snapshot(&expected))
                .expect("snapshot result");
        });
        await_snapshot_lock(&mut inspect, reader_pid, &result);
        original.commit().expect("settle original commit");
        let records = result
            .recv_timeout(Duration::from_secs(3))
            .expect("bounded snapshot result")
            .expect("read after original commit");
        worker.join().expect("snapshot worker");
        assert_eq!(records.len(), 2);
        let committed = records
            .iter()
            .find(|record| record.person_id == "PID_SNAPSHOT_COMMIT")
            .expect("the original writer's newly committed credential owner");
        assert_eq!(committed.credential_record_id, credential_id);
        assert_eq!(committed.credential_revision, 1);
    });

    let store = PostgresGovernanceStore::new(fixture.connect());
    let before = public_rows(&mut inspect);
    let state_before: Value = inspect.query_one(
        "SELECT to_jsonb(state) FROM beichen_governance.governance_state AS state WHERE singleton",
        &[],
    ).expect("governance state before reads").get(0);
    assert_eq!(
        store
            .credential_retirement_snapshot(&expected)
            .expect("settled snapshot")
            .len(),
        2
    );
    assert_eq!(
        store
            .credential_retirement_snapshot("not_the_fixture_database")
            .err()
            .expect("wrong database must fail")
            .kind(),
        XingshiFormalErrorKind::StorageIntegrity
    );
    assert_eq!(
        store
            .credential_retirement_snapshot("")
            .err()
            .expect("missing expected database must fail")
            .kind(),
        XingshiFormalErrorKind::InvalidRequest
    );

    let mut original = writer
        .transaction()
        .expect("writer retained across timeout");
    original
        .query_one(
            "SELECT revision FROM beichen_governance.governance_state WHERE singleton FOR UPDATE",
            &[],
        )
        .expect("hold original writer lock");
    let started = Instant::now();
    let error = store
        .credential_retirement_snapshot(&expected)
        .err()
        .expect("busy original writer must not become an empty snapshot");
    assert_eq!(error.kind(), XingshiFormalErrorKind::StorageUnavailable);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "bounded lock/statement timeouts"
    );
    original.rollback().expect("settle original rollback");
    assert_eq!(
        store
            .credential_retirement_snapshot(&expected)
            .expect("same connection remains usable after timeout")
            .len(),
        2
    );
    assert_eq!(
        public_rows(&mut inspect),
        before,
        "snapshot operations do not rewrite credentials"
    );
    let state_after: Value = inspect.query_one(
        "SELECT to_jsonb(state) FROM beichen_governance.governance_state AS state WHERE singleton",
        &[],
    ).expect("governance state after reads").get(0);
    assert_eq!(
        state_after, state_before,
        "snapshot does not advance governance state"
    );

    drop(store);
    drop(writer);
    drop(inspect);
    fixture.close();
}
