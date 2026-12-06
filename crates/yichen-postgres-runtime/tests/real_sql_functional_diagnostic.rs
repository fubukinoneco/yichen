#![cfg(all(windows, feature = "tcp-table-diagnostics"))]

//! One opt-in functional diagnostic, not a replacement for the original F07 gate.
//! The caller binds TEMP/TMP to its evidence parent. Only a fresh child cluster
//! and its synthetic database are used; no OS credential backend is involved.

use std::collections::BTreeSet;
use std::fs;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use postgres::Client;
use serde_json::{Value, json};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    PostgresStartOutcome, PostgresStopOutcome, WorkspaceDatabaseKey,
};
use yichen_runtime::{ExitCause, ProcessPhase, StopReason};

const ROOT_PREFIX: &str = "yichen-pg-sql-functional-";
const COMMITTED_BODY: &str = "synthetic committed update";

fn assert_owned_root(root: &Path, parent: &Path) {
    assert_eq!(root.parent(), Some(parent));
    assert!(
        root.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(ROOT_PREFIX))
    );
    assert_eq!(root.canonicalize().expect("unchanged owned root"), root);
    let metadata = fs::symlink_metadata(root).expect("owned root metadata");
    use std::os::windows::fs::MetadataExt;
    assert!(
        metadata.is_dir() && metadata.file_attributes() & 0x400 == 0,
        "no reparse root"
    );
}

struct Fixture {
    parent: PathBuf,
    root: PathBuf,
    manager: PostgresProcessManager,
    target: DatabaseTarget,
    starts: u8,
    last_stop: Option<bool>,
    cleaned: bool,
}

impl Fixture {
    fn new() -> Self {
        let runtime = PathBuf::from(
            std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared PostgreSQL runtime"),
        )
        .canonicalize()
        .expect("canonical runtime");
        let parent = std::env::temp_dir()
            .canonicalize()
            .expect("evidence parent");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = parent.join(format!("{ROOT_PREFIX}{}-{nonce}", std::process::id()));
        fs::create_dir(&root).expect("fresh owned diagnostic root");
        let root = root.canonicalize().expect("canonical diagnostic root");
        assert_owned_root(&root, &parent);
        eprintln!(
            "pg_sql_functional_fixture root={} phase=created",
            root.display()
        );
        let credential = BootstrapCredential::generate().expect("synthetic bootstrap credential");
        PostgresClusterInitializer::new(&runtime, root.join("cluster"))
            .expect("initializer")
            .initialize(&credential)
            .expect("initialize only the fresh cluster");
        let manager = PostgresProcessManager::new(&runtime, root.join("cluster"), credential)
            .expect("owned process manager");
        let key = WorkspaceDatabaseKey::new("0123456789abcdef0123456789abcdef")
            .expect("synthetic workspace key");
        let mut fixture = Self {
            parent,
            root,
            manager,
            target: DatabaseTarget::workspace(&key),
            starts: 0,
            last_stop: None,
            cleaned: false,
        };
        fixture.start();
        fixture
            .manager
            .database_catalog()
            .expect("catalog")
            .ensure_workspace_database(&key)
            .expect("synthetic workspace database");
        fixture
    }

    fn start(&mut self) -> u16 {
        assert!(
            self.starts < 2,
            "at most two starts in the fixed diagnostic batch"
        );
        self.starts += 1;
        self.last_stop = None;
        let PostgresStartOutcome::Started { port } =
            self.manager.start().expect("normal owned start")
        else {
            panic!("a stopped diagnostic must start its own PostgreSQL child");
        };
        eprintln!(
            "pg_sql_functional_start root={} ordinal={} pid={:?} port={port}",
            self.root.display(),
            self.starts,
            self.manager.snapshot().operating_system_pid
        );
        port
    }

    fn connect(&self) -> Client {
        self.manager
            .database_catalog()
            .expect("catalog")
            .connect(&self.target)
            .expect("authenticated synthetic database connection")
    }

    fn stop(&mut self) -> bool {
        if let Some(normal_stop) = self.last_stop {
            return normal_stop;
        }
        let pid = self.manager.snapshot().operating_system_pid;
        let port = self.manager.port();
        let outcome = self.manager.stop(StopReason::ApplicationShutdown);
        let port_closed = port.is_some_and(|port| {
            TcpStream::connect_timeout(
                &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
                Duration::from_millis(300),
            )
            .is_err()
        });
        let owned_alive = self.manager.owned_process_is_running();
        let snapshot = self.manager.snapshot();
        let normal_stop = matches!(outcome, Ok(PostgresStopOutcome::Stopped))
            && snapshot.phase == ProcessPhase::Stopped
            && snapshot.validate().is_ok()
            && snapshot
                .last_exit
                .as_ref()
                .is_some_and(|exit| exit.cause == ExitCause::Clean)
            && matches!(owned_alive, Ok(false))
            && port_closed;
        eprintln!(
            "pg_sql_functional_stop root={} ordinal={} pid={pid:?} port={port:?} outcome={:?} error_kind={:?} last_exit={:?} phase={:?} owned_alive={owned_alive:?} port_closed={port_closed} normal_stop={normal_stop}",
            self.root.display(),
            self.starts,
            outcome.as_ref().ok(),
            outcome.as_ref().err().map(|error| error.kind()),
            snapshot.last_exit,
            snapshot.phase
        );
        self.last_stop = Some(normal_stop);
        normal_stop
    }

    fn close(mut self) {
        assert_eq!(self.starts, 2, "the fixed two-start batch completed");
        assert_eq!(self.last_stop, Some(true), "normal final stop is proven");
        assert_owned_root(&self.root, &self.parent);
        fs::remove_dir_all(&self.root).expect("remove only the owned stopped success fixture");
        self.cleaned = true;
        eprintln!(
            "pg_sql_functional_cleanup root={} removed=true",
            self.root.display()
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        let normal_stop = self.stop();
        eprintln!(
            "pg_sql_functional_cleanup root={} removed=false retained=true panicking={} normal_stop={normal_stop}",
            self.root.display(),
            std::thread::panicking()
        );
    }
}

fn effective_connection(client: &mut Client, database: &str, port: u16, phase: &str) {
    let listen_addresses: String = client
        .query_one("SHOW listen_addresses", &[])
        .expect("effective listen addresses")
        .get(0);
    let configured_port: String = client
        .query_one("SHOW port", &[])
        .expect("effective port")
        .get(0);
    let row = client.query_one(
        "SELECT current_database() AS database_name, host(inet_server_addr()) AS server_address,
                inet_server_port() AS server_port, host(inet_client_addr()) AS client_address,
                inet_client_port() AS client_port", &[]
    ).expect("actual authenticated SQL connection endpoints");
    let actual_database: String = row.get("database_name");
    let server_address: Option<String> = row.get("server_address");
    let server_port: Option<i32> = row.get("server_port");
    let client_address: Option<String> = row.get("client_address");
    let client_port: Option<i32> = row.get("client_port");
    eprintln!(
        "pg_sql_functional_connection {}",
        json!({
            "phase": phase, "listen_addresses": listen_addresses, "configured_port": configured_port,
            "database_name": actual_database, "server_address": server_address, "server_port": server_port,
            "client_address": client_address, "client_port": client_port,
        })
    );
    assert_eq!(listen_addresses, "127.0.0.1");
    assert_eq!(
        configured_port.parse::<u16>().expect("numeric SHOW port"),
        port
    );
    assert_eq!(actual_database, database);
    assert_eq!(server_address.as_deref(), Some("127.0.0.1"));
    assert_eq!(server_port, Some(i32::from(port)));
    assert_eq!(client_address.as_deref(), Some("127.0.0.1"));
    assert!(client_port.is_some_and(|value| (1..=65535).contains(&value)));
}

fn ipv4_loopback(address: SocketAddr) -> bool {
    matches!(address, SocketAddr::V4(address) if address.ip() == &Ipv4Addr::LOCALHOST)
}

fn observe_tables_once(pid: u32, port: u16) -> bool {
    let tables = match yichen_postgres_win_spawn::compare_tcp_tables_for_process_or_port(pid, port)
    {
        Ok(tables) => tables,
        Err(error) => {
            eprintln!(
                "pg_sql_functional_tcp {}",
                json!({
                    "observed": false, "error_kind": format!("{:?}", error.kind()),
                    "os_error": error.raw_os_error(), "listener_contract": "unknown",
                    "original_f07_gate_replaced": false,
                })
            );
            return false;
        }
    };
    let mut seen = BTreeSet::new();
    let mut all_target = false;
    let mut all_classifiable = true;
    let mut all_loopback = true;
    let mut listener_target = false;
    let mut listener_rows_valid = true;
    let mut evidence = Vec::<Value>::new();
    for table in &tables {
        seen.insert((table.address_family, table.table_class));
        let all = table.is_owner_pid_all();
        let listener = table.table_class == 3;
        let owned: Vec<_> = table
            .rows
            .iter()
            .filter(|row| row.endpoint.owner_pid == pid)
            .collect();
        for row in &owned {
            let endpoint = &row.endpoint;
            if all {
                all_classifiable &= (1..=12).contains(&endpoint.state);
                if endpoint.state == 2 {
                    all_loopback &= ipv4_loopback(endpoint.local_address);
                    all_target |= endpoint.local_address.port() == port;
                }
            } else if listener {
                listener_rows_valid &= endpoint.state == 2 && ipv4_loopback(endpoint.local_address);
                listener_target |= endpoint.state == 2 && endpoint.local_address.port() == port;
            }
        }
        evidence.push(json!({
            "address_family": table.address_family, "table_class": table.table_class,
            "kind": if all { "all" } else if listener { "listener" } else { "unexpected" },
            "api_calls": table.api_calls.iter().map(|call| json!({
                "supplied_bytes": call.supplied_bytes, "reported_bytes": call.reported_bytes,
                "status": call.status,
            })).collect::<Vec<_>>(),
            "owned_rows": owned.iter().map(|row| json!({
                "owner_pid": row.endpoint.owner_pid, "state": row.endpoint.state,
                "local_address": row.endpoint.local_address, "remote_address": row.endpoint.remote_address,
                "row_offset": row.row_offset, "raw_dwords": row.raw_dwords,
            })).collect::<Vec<_>>(),
        }));
    }
    let complete = tables.len() == 4 && seen == BTreeSet::from([(2, 5), (23, 5), (2, 3), (23, 3)]);
    let listener_contract = complete && listener_target && listener_rows_valid;
    eprintln!(
        "pg_sql_functional_tcp {}",
        json!({
            "observed": true, "process_id": pid, "port": port, "tables": evidence,
            "complete_ipv4_ipv6_all_listener": complete, "listener_target_state2": listener_target,
            "all_owned_listener_rows_state2_ipv4_loopback": listener_rows_valid,
            "listener_contract": listener_contract,
            "all_owned_states_classifiable": all_classifiable,
            "all_contract": complete && all_target && all_classifiable && all_loopback,
            "raw_states_unchanged": true, "other_process_endpoints_emitted": false,
            "original_f07_gate_replaced": false,
        })
    );
    listener_contract
}

fn assert_committed_rows(client: &mut Client, phase: &str) {
    let rows = client
        .query(
            "SELECT id, body FROM public.functional_probe ORDER BY id",
            &[],
        )
        .expect("read exact synthetic rows");
    assert_eq!(rows.len(), 1, "no rolled-back row is visible: {phase}");
    assert_eq!(rows[0].get::<_, i64>("id"), 1);
    assert_eq!(rows[0].get::<_, String>("body"), COMMITTED_BODY);
    eprintln!(
        "pg_sql_functional_rows phase={phase} committed_value_matches=true rolled_back_row_absent=true"
    );
}

#[test]
#[ignore = "requires prepared YICHEN_POSTGRES_RUNTIME and tcp-table-diagnostics; binds TEMP/TMP to evidence parent"]
fn sql_commit_rollback_restart_and_effective_loopback_contract() {
    let mut fixture = Fixture::new();
    let port = fixture.manager.port().expect("first owned port");
    let pid = fixture
        .manager
        .snapshot()
        .operating_system_pid
        .expect("first owned PID");
    let mut writer = fixture.connect();
    let mut reader = fixture.connect();
    effective_connection(&mut writer, fixture.target.database_name(), port, "initial");
    // This is the one diagnostic-process IP Helper comparison, never a production startup hook.
    let listener_contract = observe_tables_once(pid, port);
    writer
        .batch_execute(
            "CREATE TABLE public.functional_probe(id bigint PRIMARY KEY, body text NOT NULL)",
        )
        .expect("create only the synthetic diagnostic table");
    let mut commit = writer.transaction().expect("commit transaction");
    assert_eq!(
        commit
            .execute(
                "INSERT INTO public.functional_probe(id, body) VALUES (1, $1)",
                &[&"synthetic initial value"]
            )
            .expect("real insert"),
        1
    );
    assert_eq!(
        commit
            .execute(
                "UPDATE public.functional_probe SET body=$1 WHERE id=1",
                &[&COMMITTED_BODY]
            )
            .expect("real update"),
        1
    );
    commit.commit().expect("durable transaction commit");
    assert_committed_rows(&mut reader, "second_connection_after_commit");

    let mut rollback = writer.transaction().expect("rollback transaction");
    assert_eq!(
        rollback
            .execute(
                "UPDATE public.functional_probe SET body=$1 WHERE id=1",
                &[&"must roll back"]
            )
            .expect("transactional update"),
        1
    );
    assert_eq!(
        rollback
            .execute(
                "INSERT INTO public.functional_probe(id, body) VALUES (2, $1)",
                &[&"must not persist"]
            )
            .expect("transactional insert"),
        1
    );
    rollback.rollback().expect("explicit transaction rollback");
    assert_committed_rows(&mut reader, "second_connection_after_rollback");
    drop(writer);
    drop(reader);
    assert!(fixture.stop(), "first normal stop");

    let restarted_port = fixture.start();
    let mut reopened = fixture.connect();
    effective_connection(
        &mut reopened,
        fixture.target.database_name(),
        restarted_port,
        "restarted",
    );
    assert_committed_rows(&mut reopened, "same_cluster_after_restart");
    drop(reopened);
    assert!(fixture.stop(), "final normal stop");
    eprintln!(
        "pg_sql_functional_result sql_commit_rollback_restart=true normal_stops=2 original_f07_gate_replaced=false"
    );
    assert!(
        listener_contract,
        "direct LISTENER evidence did not establish the original IPv4 loopback requirement; SQL results are reported separately"
    );
    fixture.close();
}
