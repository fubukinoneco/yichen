use std::fs;
#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
use std::net::TcpStream;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use yichen_contracts::{RuntimeServiceState, RuntimeSuggestedAction};
use yichen_postgres_runtime::{
    BootstrapCredential, PostgresClusterInitializer, PostgresHealth, PostgresProcessManager,
    PostgresRuntimeErrorKind, PostgresStartOutcome, PostgresStopOutcome,
};
use yichen_runtime::{ProcessPhase, StopReason};

#[cfg(windows)]
#[path = "support/startup_listener_witness.rs"]
mod startup_listener_witness;

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);
#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
const NETSTAT_OBSERVATION_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
const NATIVE_OBSERVATION_TIMEOUT: Duration = Duration::from_secs(5);

struct TestRoot(PathBuf, bool);

impl TestRoot {
    fn new() -> Self {
        let base = std::env::var_os("YICHEN_POSTGRES_PROCESS_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../var/test/postgresql-process")
            });
        assert!(base.is_absolute(), "PostgreSQL test root must be absolute");
        fs::create_dir_all(&base).expect("create PostgreSQL process test base");
        let base = base.canonicalize().expect("canonical test base");
        let root = base.join(format!(
            "{}-{}",
            std::process::id(),
            TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).expect("create fresh PostgreSQL process test root");
        assert_eq!(root.canonicalize().expect("canonical test root"), root);
        Self(root, false)
    }

    #[cfg(all(windows, feature = "tcp-table-diagnostics"))]
    fn preserve_failure_evidence(&mut self) {
        self.1 = true;
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        if self.1 {
            eprintln!(
                "postgres_process_fixture_preserved root={} reason=startup_failure",
                self.0.display()
            );
            return;
        }
        assert_eq!(
            self.0.canonicalize().expect("unchanged owned test root"),
            self.0
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            let metadata = fs::symlink_metadata(&self.0).expect("owned test root metadata");
            assert!(metadata.is_dir() && metadata.file_attributes() & 0x400 == 0);
        }
        let cleanup = fs::remove_dir_all(&self.0);
        eprintln!(
            "postgres_process_fixture_cleanup root={} result={cleanup:?}",
            self.0.display()
        );
        cleanup.expect("remove PostgreSQL process test root");
    }
}

fn runtime() -> PathBuf {
    PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("canonical runtime")
}

#[cfg(windows)]
#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn starts_authenticates_on_loopback_and_stops_normally() {
    use std::time::SystemTime;

    let runtime = runtime();
    let fixture = TestRoot::new();
    let cluster = fixture.0.join("cluster");
    let credential = BootstrapCredential::generate().expect("generate synthetic credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize fresh cluster");
    startup_listener_witness::enable_logging(&cluster).expect("fixture-only startup logging");
    let sql_credential = BootstrapCredential::from_secret(credential.expose_secret())
        .expect("reuse the fixture credential for the SQL witness");
    let mut manager =
        PostgresProcessManager::new(&runtime, &cluster, credential).expect("process manager");

    let launch_started = SystemTime::now();
    let PostgresStartOutcome::Started { port } = manager.start().expect("start owned PostgreSQL")
    else {
        panic!("fresh cluster must launch a child, not adopt an existing process");
    };
    let first_generation = manager.instance_generation().expect("first generation");
    let witness = (|| {
        if manager.health().map_err(|error| error.to_string())? != PostgresHealth::Healthy
            || manager.start().map_err(|error| error.to_string())?
                != (PostgresStartOutcome::AlreadyRunning { port })
            || manager.snapshot().phase != ProcessPhase::Running
            || manager.snapshot().validate().is_err()
        {
            return Err("owned PostgreSQL was not healthy with idempotent startup".to_owned());
        }
        let pid = manager
            .snapshot()
            .operating_system_pid
            .ok_or("missing owned postmaster PID")?;
        if !manager
            .owned_process_is_running()
            .map_err(|err| err.to_string())?
        {
            return Err("owned postmaster exited before observation".to_owned());
        }
        let evidence = startup_listener_witness::observe(
            &runtime, &fixture.0, &cluster, &sql_credential, pid, port, launch_started,
        )?;
        if !manager
            .owned_process_is_running()
            .map_err(|err| err.to_string())?
            || manager.snapshot().operating_system_pid != Some(pid)
        {
            return Err("owned postmaster changed during observation".to_owned());
        }
        Ok(evidence)
    })();

    // Reap the same owned child before surfacing any witness error.
    let stop = manager.stop(StopReason::ApplicationShutdown);
    assert_eq!(stop.expect("normal stop"), PostgresStopOutcome::Stopped);
    assert_eq!(manager.snapshot().phase, ProcessPhase::Stopped);
    assert!(manager.snapshot().validate().is_ok());
    assert!(
        !manager
            .owned_process_is_running()
            .expect("owned child stopped")
    );
    assert_eq!(
        fs::symlink_metadata(cluster.join("postmaster.pid"))
            .expect_err("postmaster must remove its lockfile")
            .kind(),
        std::io::ErrorKind::NotFound,
    );
    let post_stop_connect = startup_listener_witness::require_not_accepted(
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
    );
    eprintln!("postgres_process_listener_witness_stopped port={port} probe={post_stop_connect:?}");
    let witness = witness.expect("complete PostgreSQL loopback startup witness");
    post_stop_connect.expect("owned port is no longer accepting after normal shutdown");
    assert!(!first_generation.is_current());
    assert!(matches!(manager.start(), Ok(PostgresStartOutcome::Started { .. })));
    let second_generation = manager.instance_generation().expect("replacement generation");
    assert_ne!(first_generation.id(), second_generation.id());
    assert!(second_generation.is_current() && !first_generation.is_current());
    assert_eq!(manager.stop(StopReason::ApplicationShutdown).unwrap(), PostgresStopOutcome::Stopped);
    eprintln!(
        "postgres_process_listener_witness runtime={} root={} stopped_normally=true evidence={witness}",
        runtime.display(),
        fixture.0.display(),
    );
}

#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
#[test]
#[ignore = "diagnostic only: requires calibrated Windows TCP tables"]
fn postgres_native_tcp_listener_legacy_diagnostic() {
    let runtime = runtime();
    let mut fixture = TestRoot::new();
    let cluster = fixture.0.join("cluster");
    let credential = BootstrapCredential::generate().expect("generate credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize cluster");
    let mut manager =
        PostgresProcessManager::new(&runtime, &cluster, credential).expect("process manager");

    let start_result = manager.start();
    if let Err(error) = &start_result {
        fixture.preserve_failure_evidence();
        eprintln!(
            "postgres_process_start_failure root={} error_kind={:?} snapshot={:?}",
            fixture.0.display(),
            error.kind(),
            manager.snapshot()
        );
    }
    let PostgresStartOutcome::Started { port } = start_result.expect("start PostgreSQL") else {
        panic!("first start must launch PostgreSQL");
    };
    assert_eq!(
        manager.health().expect("health check"),
        PostgresHealth::Healthy
    );
    assert_eq!(
        manager.start().expect("idempotent start"),
        PostgresStartOutcome::AlreadyRunning { port }
    );
    assert_eq!(manager.snapshot().phase, ProcessPhase::Running);
    assert!(manager.snapshot().validate().is_ok());
    let process_id = manager
        .snapshot()
        .operating_system_pid
        .expect("running process ID");
    let owned_alive_before = manager.owned_process_is_running();
    let postmaster_identity = read_postmaster_identity(&cluster);
    let probe_stream = TcpStream::connect_timeout(
        &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
        Duration::from_millis(300),
    );
    eprintln!(
        "postgres_process_listener_context root={} pid={process_id} port={port} owned_alive_before={owned_alive_before:?} postmaster_identity={postmaster_identity:?} tcp_probe={:?}",
        fixture.0.display(),
        probe_stream
            .as_ref()
            .map(|stream| (stream.local_addr(), stream.peer_addr()))
    );
    let listener_observation =
        observe_process_listens_only_on_ipv4_loopback(process_id, port, &fixture.0);
    #[cfg(all(windows, feature = "tcp-table-diagnostics"))]
    let native_observation = observe_native_tcp_table(process_id, port, &fixture.0);
    eprintln!(
        "postgres_process_listener_context root={} pid={process_id} port={port} owned_alive_after={:?}",
        fixture.0.display(),
        manager.owned_process_is_running()
    );
    // The probe must not retain a session while the normal shutdown is measured.
    drop(probe_stream);

    // Prove normal cleanup before reporting a failed listener observation.
    let stop = manager.stop(StopReason::ApplicationShutdown);
    match &stop {
        Ok(outcome) => eprintln!(
            "postgres_process_stop root={} pid={process_id} port={port} outcome={outcome:?}",
            fixture.0.display()
        ),
        Err(error) => eprintln!(
            "postgres_process_stop root={} pid={process_id} port={port} error_kind={:?} io_kind={:?} exit_code={:?}",
            fixture.0.display(),
            error.kind(),
            error.io_kind(),
            error.process_exit_code()
        ),
    }
    assert_eq!(stop.expect("normal stop"), PostgresStopOutcome::Stopped);
    assert_eq!(manager.snapshot().phase, ProcessPhase::Stopped);
    assert!(manager.snapshot().validate().is_ok());
    let port_closed = TcpStream::connect_timeout(
        &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
        Duration::from_millis(300),
    )
    .is_err();
    eprintln!(
        "postgres_process_stopped root={} pid={process_id} port={port} phase={:?} snapshot_valid=true port_closed={port_closed}",
        fixture.0.display(),
        manager.snapshot().phase
    );
    assert!(port_closed);
    listener_observation.expect("PostgreSQL loopback listener observation");
    #[cfg(all(windows, feature = "tcp-table-diagnostics"))]
    native_observation.expect("PostgreSQL native loopback listener observation");
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn wrong_internal_credential_blocks_restart_until_explicit_stop() {
    let runtime = runtime();
    let fixture = TestRoot::new();
    let cluster = fixture.0.join("cluster");
    let correct = BootstrapCredential::generate().expect("generate credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&correct)
        .expect("initialize cluster");
    let wrong = BootstrapCredential::generate().expect("generate wrong credential");
    let mut manager =
        PostgresProcessManager::new(&runtime, &cluster, wrong).expect("process manager");

    let error = manager
        .start()
        .expect_err("wrong credential must fail startup health");
    assert_eq!(error.kind(), PostgresRuntimeErrorKind::HealthCheckFailed);
    assert_eq!(manager.snapshot().phase, ProcessPhase::RestartExhausted);
    assert_eq!(manager.port(), None);
    let status = manager.status_summary(None);
    assert_eq!(status.state, RuntimeServiceState::Blocked);
    assert_eq!(
        status.suggested_action,
        RuntimeSuggestedAction::RestartApplication
    );
    assert_eq!(status.restart_attempts_in_window, 0);
    assert_eq!(status.restart_in_ms, None);
    assert_eq!(
        manager
            .stop(StopReason::ApplicationShutdown)
            .expect("explicit stop resets blocked state"),
        PostgresStopOutcome::AlreadyStopped
    );
    assert_eq!(manager.snapshot().phase, ProcessPhase::Stopped);
}

#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
fn observe_process_listens_only_on_ipv4_loopback(
    process_id: u32,
    port: u16,
    fixture_root: &Path,
) -> Result<(), String> {
    #[cfg(windows)]
    let tool = {
        let system_root = PathBuf::from(
            std::env::var_os("SystemRoot").ok_or("SystemRoot is unavailable for netstat")?,
        );
        if !system_root.is_absolute() {
            return Err("SystemRoot must be absolute for netstat".to_owned());
        }
        system_root.join("System32").join("netstat.exe")
    };
    #[cfg(not(windows))]
    let tool = PathBuf::from("netstat");
    eprintln!(
        "postgres_process_listener root={} pid={process_id} port={port} tool={} args=-ano",
        fixture_root.display(),
        tool.display()
    );
    let output = match bounded_netstat_output(&tool, fixture_root) {
        Ok(output) => output,
        Err(error) => {
            eprintln!(
                "postgres_process_listener tool={} observation_error={error:?}",
                tool.display()
            );
            return Err(format!("run netstat: {error}"));
        }
    };
    let process_id_text = process_id.to_string();
    let output_text = String::from_utf8_lossy(&output.stdout);
    let port_suffix = format!(":{port}");
    let related_rows: Vec<&str> = output_text
        .lines()
        .filter(|line| {
            let fields: Vec<&str> = line.split_ascii_whitespace().collect();
            fields.len() >= 5
                && fields.first() == Some(&"TCP")
                && (fields.last() == Some(&process_id_text.as_str())
                    || fields[1].ends_with(&port_suffix)
                    || fields[2].ends_with(&port_suffix))
        })
        .collect();
    eprintln!(
        "postgres_process_listener root={} pid={process_id} port={port} tool={} status={} observed_tcp_rows={related_rows:?}",
        fixture_root.display(),
        tool.display(),
        output.status
    );
    let observation = if !output.status.success() {
        Err(format!("netstat failed: {}", output.status))
    } else {
        validate_process_listener_rows(&output_text, process_id, port)
    };
    if observation.is_err() {
        eprintln!(
            "postgres_process_listener_failure observation={observation:?} stderr={:?}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    observation
}

fn validate_process_listener_rows(
    output_text: &str,
    process_id: u32,
    port: u16,
) -> Result<(), String> {
    let process_id_text = process_id.to_string();
    let mut listeners = Vec::new();
    for line in output_text.lines() {
        let fields: Vec<&str> = line.split_ascii_whitespace().collect();
        if fields.len() < 5
            || fields.first() != Some(&"TCP")
            || fields[3] != "LISTENING"
            || fields.last() != Some(&process_id_text.as_str())
        {
            continue;
        }
        let address: SocketAddr = fields[1]
            .parse()
            .map_err(|_| format!("Invalid owned PostgreSQL listener address: {}", fields[1]))?;
        if !matches!(address, SocketAddr::V4(address) if address.ip() == &Ipv4Addr::LOCALHOST) {
            return Err(format!(
                "PostgreSQL must not listen outside its IPv4 loopback address: {address}"
            ));
        }
        listeners.push(address);
    }
    if !listeners.iter().any(|address| address.port() == port) {
        return Err(format!(
            "PostgreSQL listener must be visible in LISTENING state for owned PID {process_id} and port {port}: {listeners:?}"
        ));
    }
    Ok(())
}

#[test]
fn listener_rows_accept_owned_target_loopback_listener() {
    let rows = "TCP 0.0.0.0:9024 0.0.0.0:0 LISTENING 7\n\
                TCP 127.0.0.1:9024 0.0.0.0:0 LISTENING 17160\n\
                TCP 192.168.5.10:9025 192.168.5.11:80 ESTABLISHED 17160\n\
                UDP 0.0.0.0:9026 *:* 17160\n";
    assert!(validate_process_listener_rows(rows, 17160, 9024).is_ok());
}

#[test]
fn listener_rows_reject_established_only_stage_sample() {
    let rows = "  TCP    127.0.0.1:9024         127.0.0.1:13276        ESTABLISHED     17160\n\
                  TCP    127.0.0.1:13276        127.0.0.1:9024         ESTABLISHED     80216\n";
    let error = validate_process_listener_rows(rows, 17160, 9024)
        .expect_err("an accepted connection must not count as a listening socket");
    assert!(error.contains("LISTENING"));
}

#[test]
fn listener_rows_require_owned_pid_and_target_port() {
    let rows = "TCP 127.0.0.1:9024 0.0.0.0:0 LISTENING 7\n\
                TCP 127.0.0.1:9025 0.0.0.0:0 LISTENING 17160\n";
    assert!(validate_process_listener_rows(rows, 17160, 9024).is_err());
}

#[test]
fn listener_rows_reject_non_ipv4_loopback_listeners() {
    for address in ["0.0.0.0", "192.168.5.10", "127.0.0.2", "[::]", "[::1]"] {
        let rows = format!(
            "TCP 127.0.0.1:9024 0.0.0.0:0 LISTENING 17160\n\
             TCP {address}:9025 0.0.0.0:0 LISTENING 17160\n"
        );
        assert!(
            validate_process_listener_rows(&rows, 17160, 9024).is_err(),
            "unexpected owned listening address: {address}"
        );
    }
}

#[test]
fn listener_rows_reject_malformed_owned_listener() {
    let rows = "TCP 127.0.0.1:9024 0.0.0.0:0 LISTENING 17160\n\
                TCP not-an-endpoint 0.0.0.0:0 LISTENING 17160\n";
    assert!(validate_process_listener_rows(rows, 17160, 9024).is_err());
}

#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
fn read_postmaster_identity(cluster_root: &Path) -> Result<(u32, u16), String> {
    let content = fs::read_to_string(cluster_root.join("postmaster.pid"))
        .map_err(|error| format!("read owned postmaster.pid: {error}"))?;
    let mut lines = content.lines();
    let process_id = lines
        .next()
        .ok_or("postmaster.pid has no PID")?
        .trim()
        .parse()
        .map_err(|error| format!("parse owned postmaster PID: {error}"))?;
    let port = lines
        .nth(2)
        .ok_or("postmaster.pid has no port")?
        .trim()
        .parse()
        .map_err(|error| format!("parse owned postmaster port: {error}"))?;
    Ok((process_id, port))
}

#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
fn bounded_netstat_output(tool: &Path, fixture_root: &Path) -> Result<Output, String> {
    let mut command = Command::new(tool);
    command.arg("-ano");
    bounded_diagnostic_output(
        command,
        fixture_root,
        "netstat",
        NETSTAT_OBSERVATION_TIMEOUT,
    )
}

fn bounded_diagnostic_output(
    mut command: Command,
    fixture_root: &Path,
    label: &str,
    timeout: Duration,
) -> Result<Output, String> {
    let stdout_path = fixture_root.join(format!("{label}.stdout"));
    let stderr_path = fixture_root.join(format!("{label}.stderr"));
    let stdout = fs::File::create(&stdout_path)
        .map_err(|error| format!("create owned {label} stdout: {error}"))?;
    let stderr = fs::File::create(&stderr_path)
        .map_err(|error| format!("create owned {label} stderr: {error}"))?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("spawn {label}: {error}"))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                let terminated = child.kill();
                let reaped = child.wait();
                return Err(format!(
                    "observe {label}: {error}; terminate={terminated:?}; reap={reaped:?}"
                ));
            }
        }
        if started.elapsed() >= timeout {
            let terminated = child.kill();
            let reaped = child.wait();
            return Err(format!(
                "{label} timed out after {timeout:?}; terminate={terminated:?}; reap={reaped:?}"
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    Ok(Output {
        status,
        stdout: fs::read(stdout_path)
            .map_err(|error| format!("read owned {label} stdout: {error}"))?,
        stderr: fs::read(stderr_path)
            .map_err(|error| format!("read owned {label} stderr: {error}"))?,
    })
}

#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct NativeTcpEndpoint {
    owner_pid: u32,
    state: u32,
    local_address: SocketAddr,
    remote_address: SocketAddr,
}

#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
#[derive(serde::Serialize, serde::Deserialize)]
struct NativeTcpSnapshot {
    process_id: u32,
    port: u16,
    endpoints: Vec<NativeTcpEndpoint>,
    #[serde(default)]
    table_comparison: Vec<serde_json::Value>,
}

#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
fn observe_native_tcp_table(process_id: u32, port: u16, fixture_root: &Path) -> Result<(), String> {
    let result = (|| {
        let mut command = Command::new(std::env::current_exe().map_err(|error| error.to_string())?);
        command
            .args([
                "--exact",
                "postgres_native_tcp_table_probe_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("YICHEN_POSTGRES_NATIVE_PROBE_ROOT", fixture_root)
            .env("YICHEN_POSTGRES_NATIVE_PROBE_PID", process_id.to_string())
            .env("YICHEN_POSTGRES_NATIVE_PROBE_PORT", port.to_string());
        let output = bounded_diagnostic_output(
            command,
            fixture_root,
            "native-tcp-table",
            NATIVE_OBSERVATION_TIMEOUT,
        )?;
        if !output.status.success() {
            return Err(format!(
                "native TCP table child failed: {}; stdout={:?}; stderr={:?}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let snapshot_path = fixture_root.join("native-tcp-table.json");
        if fs::metadata(&snapshot_path)
            .map_err(|error| error.to_string())?
            .len()
            > 1024 * 1024
        {
            return Err("native TCP table snapshot exceeded its output bound".to_owned());
        }
        let snapshot: NativeTcpSnapshot =
            serde_json::from_slice(&fs::read(snapshot_path).map_err(|error| error.to_string())?)
                .map_err(|error| format!("decode native TCP table snapshot: {error}"))?;
        if snapshot.process_id != process_id || snapshot.port != port {
            return Err("native TCP table snapshot scope changed".to_owned());
        }
        if snapshot.endpoints.iter().any(|row| {
            row.owner_pid != process_id
                && row.local_address.port() != port
                && row.remote_address.port() != port
        }) {
            return Err("native TCP table snapshot contained unrelated endpoints".to_owned());
        }
        eprintln!(
            "postgres_process_listener_native root={} pid={process_id} port={port} api=GetExtendedTcpTable owner_pid_all=true status={} related_rows={:?}",
            fixture_root.display(),
            output.status,
            snapshot.endpoints
        );
        // Retain only filtered observation evidence in the owned command log;
        // fixture cleanup remains unchanged even when the strict assertion fails.
        eprintln!(
            "postgres_native_tcp_table_comparison={}",
            serde_json::to_string(&snapshot.table_comparison).map_err(|error| error.to_string())?
        );
        validate_native_listener_rows(&snapshot.endpoints, process_id, port)
    })();
    eprintln!(
        "postgres_process_listener_native_result root={} pid={process_id} port={port} observation={result:?}",
        fixture_root.display()
    );
    result
}

#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
fn validate_native_listener_rows(
    rows: &[NativeTcpEndpoint],
    process_id: u32,
    port: u16,
) -> Result<(), String> {
    // MIB_TCP_STATE_LISTEN is 2, not ESTABLISHED (5). Both address families are
    // inspected so an owned IPv6/wildcard listener cannot be silently omitted.
    let mut target_found = false;
    for row in rows
        .iter()
        .filter(|row| row.owner_pid == process_id)
    {
        // Unknown/reserved states cannot establish absence of other listeners.
        if !(1..=12).contains(&row.state) {
            return Err(format!("Owned native endpoint has an unclassifiable MIB state: {}", row.state));
        }
        if row.state != 2 {
            continue;
        }
        if !matches!(row.local_address, SocketAddr::V4(address) if address.ip() == &Ipv4Addr::LOCALHOST)
        {
            return Err(format!(
                "Owned native listener is not IPv4 loopback: {:?}",
                row.local_address
            ));
        }
        target_found |= row.local_address.port() == port;
    }
    if !target_found {
        return Err(format!(
            "Native LISTEN state must exist for owned PID {process_id} and port {port}"
        ));
    }
    Ok(())
}

#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
#[test]
#[ignore = "bounded native TCP-table child; invoked only by its exact owned fixture"]
fn postgres_native_tcp_table_probe_child() {
    let fixture_root = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_NATIVE_PROBE_ROOT").expect("owned native probe root"),
    );
    assert!(
        fixture_root.is_absolute(),
        "native probe root must be absolute"
    );
    let fixture_root = fixture_root
        .canonicalize()
        .expect("canonical owned native probe root");
    let process_id = std::env::var("YICHEN_POSTGRES_NATIVE_PROBE_PID")
        .expect("owned native probe PID")
        .parse::<u32>()
        .expect("numeric owned native probe PID");
    let port = std::env::var("YICHEN_POSTGRES_NATIVE_PROBE_PORT")
        .expect("owned native probe port")
        .parse::<u16>()
        .expect("numeric owned native probe port");
    let observations =
        yichen_postgres_win_spawn::compare_tcp_tables_for_process_or_port(process_id, port)
            .expect("bounded Windows owner-PID ALL/LISTENER comparison");
    let endpoints = observations
        .iter()
        .filter(|table| table.is_owner_pid_all())
        .flat_map(|table| table.rows.iter().map(|row| row.endpoint))
        .map(|row| NativeTcpEndpoint {
            owner_pid: row.owner_pid,
            state: row.state,
            local_address: row.local_address,
            remote_address: row.remote_address,
        })
        .collect();
    let table_comparison = observations
        .iter()
        .map(|table| {
            serde_json::json!({
                "address_family": table.address_family,
                "table_class": table.table_class,
                "api_status": 0,
                "returned_bytes": table.returned_bytes,
                "row_bytes": table.row_bytes,
                "table_offset": table.table_offset,
                "rows": table.rows.iter().map(|row| serde_json::json!({
                    "owner_pid": row.endpoint.owner_pid,
                    "state": row.endpoint.state,
                    "local_address": row.endpoint.local_address,
                    "remote_address": row.endpoint.remote_address,
                    "raw_dwords": row.raw_dwords,
                })).collect::<Vec<_>>()
            })
        })
        .collect();
    let snapshot = NativeTcpSnapshot {
        process_id,
        port,
        endpoints,
        table_comparison,
    };
    let bytes = serde_json::to_vec(&snapshot).expect("encode filtered observation");
    assert!(
        bytes.len() <= 1024 * 1024,
        "native observation output bound"
    );
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(fixture_root.join("native-tcp-table.json"))
        .expect("create fresh owned native TCP table snapshot");
    use std::io::Write;
    let mut file = file;
    file.write_all(&bytes)
        .expect("write filtered native TCP table snapshot");
}

#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
#[test]
fn native_listener_rows_require_listen_state_owned_pid_and_target_port() {
    let row = |owner_pid, state, local: &str| NativeTcpEndpoint {
        owner_pid,
        state,
        local_address: local.parse().expect("local"),
        remote_address: "0.0.0.0:0".parse().expect("remote"),
    };
    assert!(validate_native_listener_rows(&[row(57292, 2, "127.0.0.1:6314")], 57292, 6314).is_ok());
    assert!(
        validate_native_listener_rows(&[row(57292, 5, "127.0.0.1:6314")], 57292, 6314).is_err()
    );
    assert!(
        validate_native_listener_rows(&[row(57292, 0, "127.0.0.1:6314")], 57292, 6314).is_err()
    );
    assert!(validate_native_listener_rows(&[row(7, 2, "127.0.0.1:6314")], 57292, 6314).is_err());
    assert!(
        validate_native_listener_rows(&[row(57292, 2, "127.0.0.1:6315")], 57292, 6314).is_err()
    );
}

#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
#[test]
fn native_listener_rows_reject_non_ipv4_loopback_even_with_valid_target() {
    for local in [
        "0.0.0.0:6315",
        "127.0.0.2:6315",
        "192.168.5.10:6315",
        "[::]:6315",
        "[::1]:6315",
    ] {
        let rows = [
            NativeTcpEndpoint {
                owner_pid: 57292,
                state: 2,
                local_address: "127.0.0.1:6314".parse().expect("local target"),
                remote_address: "0.0.0.0:0".parse().expect("remote"),
            },
            NativeTcpEndpoint {
                owner_pid: 57292,
                state: 2,
                local_address: local.parse().expect("other local"),
                remote_address: "0.0.0.0:0".parse().expect("remote"),
            },
        ];
        assert!(validate_native_listener_rows(&rows, 57292, 6314).is_err());
    }
}

#[cfg(all(windows, feature = "tcp-table-diagnostics"))]
mod same_process_tcp_diagnostic {
    use super::{
        NATIVE_OBSERVATION_TIMEOUT, NativeTcpEndpoint, bounded_diagnostic_output,
        validate_native_listener_rows,
    };
    use std::fs;
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::os::windows::fs::MetadataExt;
    use std::os::windows::io::AsSocket;
    use std::path::{Component, Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, Instant};

    const SELECTOR: &str =
        "same_process_tcp_diagnostic::postgres_same_process_tcp_listener_calibration";
    const ROOT_ENV: &str = "YICHEN_POSTGRES_SAME_PROCESS_TCP_ROOT";
    const TABLE2_SELECTOR: &str =
        "same_process_tcp_diagnostic::postgres_same_process_tcp_table2_calibration";
    const TABLE2_ROOT_ENV: &str = "YICHEN_POSTGRES_SAME_PROCESS_TCP_TABLE2_ROOT";
    const CHILD_ROOT_ENV: &str = "YICHEN_POSTGRES_SAME_PROCESS_TCP_CHILD_ROOT";
    const NONCE_ENV: &str = "YICHEN_POSTGRES_SAME_PROCESS_TCP_SCOPE_NONCE";
    const PARENT_PID_ENV: &str = "YICHEN_POSTGRES_SAME_PROCESS_TCP_PARENT_PID";
    const SOCKET_OPERATION_TIMEOUT: Duration = Duration::from_millis(250);
    const SNAPSHOT_BYTES_LIMIT: usize = 1024 * 1024;

    #[test]
    fn mixed_valid_listener_and_unknown_owned_state_is_not_a_strict_pass() {
        let valid = NativeTcpEndpoint {
            owner_pid: 57292,
            state: 2,
            local_address: "127.0.0.1:6314".parse().expect("owned listener"),
            remote_address: "0.0.0.0:0".parse().expect("unused remote"),
        };
        for state in [0, 13, 100, u32::MAX] {
            for local in ["0.0.0.0:6315", "[::]:6315", "127.0.0.1:6315"] {
                let unknown = NativeTcpEndpoint {
                    owner_pid: 57292,
                    state,
                    local_address: local.parse().expect("synthetic endpoint"),
                    remote_address: "0.0.0.0:0".parse().expect("unused remote"),
                };
                assert!(validate_native_listener_rows(&[valid.clone(), unknown], 57292, 6314).is_err());
            }
        }
        let foreign_unknown = NativeTcpEndpoint { owner_pid: 57293, state: 0, ..valid.clone() };
        assert!(validate_native_listener_rows(&[valid, foreign_unknown], 57292, 6314).is_ok());
    }

    #[test]
    fn raw_state_evidence_keeps_the_existing_strict_listener_contract() {
        for state in [0, 1, 2, 5, 6, 100] {
            let row = NativeTcpEndpoint {
                owner_pid: 57292,
                state,
                local_address: "127.0.0.1:6314".parse().expect("synthetic local endpoint"),
                remote_address: "0.0.0.0:0".parse().expect("synthetic remote endpoint"),
            };
            assert_eq!(
                validate_native_listener_rows(&[row], 57292, 6314).is_ok(),
                state == 2,
                "raw state {state} must not be reclassified",
            );
        }
    }

    #[test]
    #[ignore = "collection-only fresh same-process TCP calibration; no PostgreSQL startup or strict-gate replacement"]
    fn postgres_same_process_tcp_listener_calibration() {
        run_calibration(false);
    }

    #[test]
    #[ignore = "opt-in table2 collection only; no PostgreSQL startup, strict PASS, or observer replacement"]
    fn postgres_same_process_tcp_table2_calibration() {
        run_calibration(true);
    }

    fn run_calibration(include_table2: bool) {
        let selector = if include_table2 { TABLE2_SELECTOR } else { SELECTOR };
        let snapshot_name = if include_table2 { "same-process-tcp-table2.json" } else { "same-process-tcp.json" };
        if let Some(root) = std::env::var_os(CHILD_ROOT_ENV) {
            let root = PathBuf::from(root);
            let result = collect_same_process_snapshot(&root, include_table2);
            if let Err(error) = &result {
                let _ = write_fresh_json(
                    &root.join("child-error.json"),
                    &serde_json::json!({
                        "collection_completed": false,
                        "error": error,
                        "process_id": std::process::id(),
                        "owned_sockets_dropped_on_return": true,
                        "pg_started": false,
                    }),
                );
            }
            result.expect("same-process diagnostic collection; not PostgreSQL strict PASS");
            return;
        }

        let root = fresh_diagnostic_root(if include_table2 { TABLE2_ROOT_ENV } else { ROOT_ENV })
            .expect("fresh owned TCP diagnostic root");
        let mut scope_nonce = [0_u8; 16];
        getrandom::fill(&mut scope_nonce).expect("synthetic diagnostic scope nonce");
        let scope_nonce = hex_nonce(&scope_nonce);
        let executable = std::env::current_exe().expect("diagnostic test executable");
        let mut command = Command::new(&executable);
        command
            .args(["--exact", selector, "--ignored", "--nocapture", "--test-threads=1"])
            .env(CHILD_ROOT_ENV, &root)
            .env(NONCE_ENV, &scope_nonce)
            .env(PARENT_PID_ENV, std::process::id().to_string());
        let observation = bounded_diagnostic_output(
            command,
            &root,
            "same-process-tcp-child",
            NATIVE_OBSERVATION_TIMEOUT,
        );
        let mut receipt = serde_json::json!({
            "schema_version": 1,
            "scope": "fresh held IPv4 loopback listener/client/accepted and observer in one child",
            "selector": selector,
            "observer_artifact": executable,
            "parent_process_id": std::process::id(),
            "scope_nonce": scope_nonce,
            "child_observation_budget_ms": NATIVE_OBSERVATION_TIMEOUT.as_millis(),
            "collection_completed": false,
            "owned_socket_state_comparison_collected": false,
            "pg_started": false,
            "pg_strict_gate_retested": false,
            "collection_success_is_not_pg_strict_pass": true,
        });
        if include_table2 {
            receipt["table2_diagnostic_only"] = serde_json::json!(true);
            receipt["table2_collection_is_not_strict_pass"] = serde_json::json!(true);
        }
        let result = (|| -> Result<(), String> {
            let output = observation?;
            receipt["child_natural_exit_code"] = serde_json::json!(output.status.code());
            if output.stdout.len() > 64 * 1024 || output.stderr.len() > 64 * 1024 {
                return Err("owned diagnostic child output exceeded its bound".to_owned());
            }
            if !output.status.success() {
                return Err(format!("owned diagnostic child failed: {}", output.status));
            }
            let path = root.join(snapshot_name);
            if fs::metadata(&path).map_err(|error| error.to_string())?.len()
                > SNAPSHOT_BYTES_LIMIT as u64
            {
                return Err("same-process snapshot exceeded its bound".to_owned());
            }
            let snapshot: serde_json::Value = serde_json::from_slice(
                &fs::read(path).map_err(|error| error.to_string())?,
            )
            .map_err(|error| format!("decode owned same-process snapshot: {error}"))?;
            if snapshot["scope_nonce"] != scope_nonce
                || snapshot["parent_process_id"].as_u64() != Some(u64::from(std::process::id()))
                || snapshot["same_process_owner_and_observer"] != true
                || snapshot["owned_sockets_dropped"] != true
                || snapshot["cleanup_connect_failed"] != true
                || snapshot["collection_completed"] != true
                || snapshot["owned_socket_state_comparison_collected"] != true
            {
                return Err("same-process snapshot scope/collection/cleanup mismatch".to_owned());
            }
            if include_table2 && (snapshot["table2_diagnostic_only"] != true
                || snapshot["table2_observations"].as_array().map(Vec::len) != Some(2)) {
                return Err("table2 snapshot must retain both family results including Unknown".to_owned());
            }
            receipt["observer_process_id"] = snapshot["process_id"].clone();
            receipt["port"] = snapshot["port"].clone();
            receipt["all_ipv4_exact_raw_listen_state_2_observed"] =
                snapshot["all_ipv4_exact_raw_listen_state_2_observed"].clone();
            receipt["collection_completed"] = serde_json::json!(true);
            receipt["owned_socket_state_comparison_collected"] =
                snapshot["owned_socket_state_comparison_collected"].clone();
            receipt["owned_sockets_dropped"] = snapshot["owned_sockets_dropped"].clone();
            receipt["cleanup_connect_failed"] = snapshot["cleanup_connect_failed"].clone();
            if include_table2 {
                receipt["table2_observations"] = snapshot["table2_observations"].clone();
                receipt["original_comparison_unknown"] = snapshot["original_comparison_unknown"].clone();
            }
            Ok(())
        })();
        if let Err(error) = &result {
            receipt["error"] = serde_json::json!(error);
        }
        write_fresh_json(&root.join("receipt.json"), &receipt)
            .expect("write collection-only TCP receipt");
        eprintln!("same_process_tcp_collection_receipt={receipt}");
        result.expect("diagnostic collection completed; original PostgreSQL strict gate unchanged");
    }

    fn fresh_diagnostic_root(root_env: &str) -> Result<PathBuf, String> {
        let requested = PathBuf::from(std::env::var_os(root_env).ok_or("fresh diagnostic root is required")?);
        if !requested.is_absolute()
            || requested.components().any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        {
            return Err("diagnostic root must be an absolute non-traversing fresh path".to_owned());
        }
        let parent = requested.parent().ok_or("diagnostic root has no parent")?;
        check_diagnostic_directory(parent)?;
        let parent = parent.canonicalize().map_err(|error| error.to_string())?;
        let root = parent.join(requested.file_name().ok_or("diagnostic root has no final name")?);
        fs::create_dir(&root).map_err(|error| format!("create fresh diagnostic root: {error}"))?;
        check_diagnostic_directory(&root)?;
        Ok(root)
    }

    fn check_diagnostic_directory(root: &Path) -> Result<(), String> {
        if !root.is_absolute() {
            return Err("diagnostic directory must be absolute".to_owned());
        }
        for ancestor in root.ancestors() {
            let metadata = fs::symlink_metadata(ancestor).map_err(|error| error.to_string())?;
            if !metadata.is_dir() || metadata.file_attributes() & 0x400 != 0 {
                return Err("diagnostic directory redirection is refused".to_owned());
            }
        }
        Ok(())
    }

    fn collect_same_process_snapshot(root: &Path, include_table2: bool) -> Result<(), String> {
        check_diagnostic_directory(root)?;
        let scope_nonce = std::env::var(NONCE_ENV).map_err(|error| error.to_string())?;
        if scope_nonce.len() != 32 || !scope_nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid bounded diagnostic scope nonce".to_owned());
        }
        let parent_process_id = std::env::var(PARENT_PID_ENV)
            .map_err(|error| error.to_string())?
            .parse::<u32>()
            .map_err(|error| error.to_string())?;
        if parent_process_id == 0 || parent_process_id == std::process::id() {
            return Err("diagnostic child requires its distinct owned parent".to_owned());
        }
        let started = Instant::now();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|error| error.to_string())?;
        let listener_address = listener.local_addr().map_err(|error| error.to_string())?;
        let port = listener_address.port();
        let mut client = TcpStream::connect_timeout(&listener_address, SOCKET_OPERATION_TIMEOUT)
            .map_err(|error| format!("connect synthetic loopback client: {error}"))?;
        listener.set_nonblocking(true).map_err(|error| error.to_string())?;
        let accept_started = Instant::now();
        let mut accepted = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if accept_started.elapsed() >= SOCKET_OPERATION_TIMEOUT {
                        return Err("owned synthetic listener accept exceeded its bound".to_owned());
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => return Err(format!("accept synthetic client: {error}")),
            }
        };
        for stream in [&client, &accepted] {
            stream.set_read_timeout(Some(SOCKET_OPERATION_TIMEOUT)).map_err(|error| error.to_string())?;
            stream.set_write_timeout(Some(SOCKET_OPERATION_TIMEOUT)).map_err(|error| error.to_string())?;
            stream.set_nodelay(true).map_err(|error| error.to_string())?;
        }
        let client_local = client.local_addr().map_err(|error| error.to_string())?;
        let client_peer = client.peer_addr().map_err(|error| error.to_string())?;
        let accepted_local = accepted.local_addr().map_err(|error| error.to_string())?;
        let accepted_peer = accepted.peer_addr().map_err(|error| error.to_string())?;
        if client_peer != listener_address || accepted_local != listener_address || accepted_peer != client_local {
            return Err("held socket endpoint identities do not match the fresh listener".to_owned());
        }
        let before = exchange_nonce(&mut client, &mut accepted, "before", started)?;
        let owned_socket_state_before_table_sample = read_owned_socket_states(
            &listener, &client, &accepted, "before_table_sample", started,
        );
        let sample_started_us = started.elapsed().as_micros();
        let process_id = std::process::id();
        let table2_started_us = started.elapsed().as_micros();
        let table2_observations = if include_table2 {
            Some(yichen_postgres_win_spawn::observe_tcp_table2_for_process_or_port(process_id, port)
                .map_err(|error| format!("invalid table2 diagnostic scope: {error}"))?)
        } else { None };
        let table2_finished_us = started.elapsed().as_micros();
        let original_started_us = started.elapsed().as_micros();
        let (observations, original_comparison_unknown) =
            match yichen_postgres_win_spawn::compare_tcp_tables_for_process_or_port(process_id, port) {
                Ok(observations) => (observations, None),
                Err(error) if include_table2 => (Vec::new(), Some(serde_json::json!({
                    "result_kind": "unknown", "reason": error.to_string(),
                    "native_error": error.raw_os_error(),
                }))),
                Err(error) => return Err(format!("collect original ALL/LISTENER tables: {error}")),
            };
        let original_finished_us = started.elapsed().as_micros();
        let buffer_canary_observations = if include_table2 {
            let mut variants = Vec::new();
            for (ordered, initial_fill) in [(false, 0xa5_u8), (false, 0x5a_u8), (true, 0_u8)] {
                let variant_started_us = started.elapsed().as_micros();
                let result = yichen_postgres_win_spawn::compare_tcp_tables_with_buffer_canary(
                    process_id, port, ordered, initial_fill,
                );
                let variant_finished_us = started.elapsed().as_micros();
                let mut variant = serde_json::json!({
                    "ordered": ordered, "initial_fill_byte": initial_fill,
                    "started_elapsed_us": variant_started_us,
                    "finished_elapsed_us": variant_finished_us,
                    "state_namespace": "MIB_TCP_STATE", "state_reclassification": false,
                    "strict_gate_replacement": false,
                });
                match result {
                    Ok(tables) => {
                        variant["result_kind"] = serde_json::json!("observed");
                        variant["tables"] = serde_json::json!(comparison_json(&tables, process_id, port));
                    }
                    Err(error) => {
                        variant["result_kind"] = serde_json::json!("unknown");
                        variant["reason"] = serde_json::json!(error.to_string());
                        variant["native_error"] = serde_json::json!(error.raw_os_error());
                    }
                }
                variants.push(variant);
            }
            Some(variants)
        } else { None };
        let sample_finished_us = started.elapsed().as_micros();
        let owned_socket_state_after_table_sample = read_owned_socket_states(
            &listener, &client, &accepted, "after_table_sample", started,
        );
        let after = exchange_nonce(&mut client, &mut accepted, "after", started)?;
        if listener.local_addr().map_err(|error| error.to_string())? != listener_address {
            return Err("listener endpoint changed while sampling".to_owned());
        }
        let context_started_us = started.elapsed().as_micros();
        let context = yichen_postgres_win_spawn::read_current_tcp_diagnostic_context();
        let context_finished_us = started.elapsed().as_micros();
        let tables = comparison_json(&observations, process_id, port);
        let raw_listen_observed = observations.iter().filter(|table| table.is_owner_pid_all())
            .flat_map(|table| &table.rows).any(|row| {
                row.endpoint.owner_pid == process_id && row.endpoint.state == 2
                    && row.endpoint.local_address == listener_address
            });
        drop(accepted);
        drop(client);
        drop(listener);
        let cleanup_probe = TcpStream::connect_timeout(&listener_address, SOCKET_OPERATION_TIMEOUT);
        let cleanup_connect_failed = cleanup_probe.is_err();
        let cleanup_connect_error_kind = cleanup_probe.as_ref().err().map(|error| format!("{:?}", error.kind()));
        drop(cleanup_probe);
        let execution_context = serde_json::json!({
            "process_id": context.process_id,
            "thread_id": context.thread_id,
            "pointer_width_bits": context.pointer_width_bits,
            "is_wow64_process": context.is_wow64_process,
            "session_id": context.session_id,
            "session_id_source": "GetTokenInformation(TokenSessionId) on current process token",
            "token_elevated": context.token_elevated,
            "token_integrity_rid": context.token_integrity_rid,
            "network_compartment_scope": context.network_compartment_scope,
            "network_compartment_id": context.network_compartment_id,
            "network_compartment_source": "GetCurrentThreadCompartmentScope on observer thread",
            "loaded_module_paths": context.module_paths.iter().map(|(module, path)| serde_json::json!({
                "module": module, "path": path,
            })).collect::<Vec<_>>(),
            "unknown_fields": context.unavailable.iter().map(|(field, reason, os_error)| serde_json::json!({
                "field": field, "reason": reason, "os_error": os_error,
            })).collect::<Vec<_>>(),
            "started_elapsed_us": context_started_us,
            "finished_elapsed_us": context_finished_us,
        });
        let mut snapshot = serde_json::json!({
            "schema_version": 1,
            "scope_nonce": scope_nonce,
            "parent_process_id": parent_process_id,
            "process_id": process_id,
            "port": port,
            "same_process_owner_and_observer": true,
            "listener_address": listener_address,
            "client_local_address": client_local,
            "client_peer_address": client_peer,
            "accepted_local_address": accepted_local,
            "accepted_peer_address": accepted_peer,
            "before_exchange": before,
            "owned_socket_state_before_table_sample": owned_socket_state_before_table_sample,
            "sample_started_elapsed_us": sample_started_us,
            "sample_finished_elapsed_us": sample_finished_us,
            "owned_socket_state_after_table_sample": owned_socket_state_after_table_sample,
            "after_exchange": after,
            "owned_socket_state_comparison_collected": true,
            "table_comparison": tables,
            "all_ipv4_exact_raw_listen_state_2_observed": raw_listen_observed,
            "execution_context": execution_context,
            "owned_sockets_dropped": true,
            "cleanup_connect_failed": cleanup_connect_failed,
            "cleanup_connect_error_kind": cleanup_connect_error_kind,
            "collection_completed": cleanup_connect_failed,
            "pg_started": false,
            "pg_strict_gate_retested": false,
        });
        if let Some(table2_observations) = table2_observations {
            snapshot["table2_diagnostic_only"] = serde_json::json!(true);
            snapshot["table2_collection_is_not_strict_pass"] = serde_json::json!(true);
            snapshot["table2_shares_ip_helper_not_proven_independent"] = serde_json::json!(true);
            snapshot["table2_started_elapsed_us"] = serde_json::json!(table2_started_us);
            snapshot["table2_finished_elapsed_us"] = serde_json::json!(table2_finished_us);
            snapshot["original_comparison_started_elapsed_us"] = serde_json::json!(original_started_us);
            snapshot["original_comparison_finished_elapsed_us"] = serde_json::json!(original_finished_us);
            snapshot["original_comparison_unknown"] = serde_json::json!(original_comparison_unknown);
            snapshot["table2_observations"] = serde_json::json!(table2_observations.iter().map(table2_json).collect::<Vec<_>>());
            snapshot["buffer_canary_observations"] = serde_json::json!(buffer_canary_observations);
        }
        write_fresh_json(&root.join(if include_table2 { "same-process-tcp-table2.json" } else { "same-process-tcp.json" }), &snapshot)?;
        if !cleanup_connect_failed {
            return Err("fresh port still accepted a connection after owned socket cleanup".to_owned());
        }
        Ok(())
    }

    fn comparison_json(
        tables: &[yichen_postgres_win_spawn::TcpTableComparison], process_id: u32, port: u16,
    ) -> Vec<serde_json::Value> {
        tables.iter().map(|table| {
            let rows: Vec<serde_json::Value> = table.rows.iter().filter(|row| {
                row.endpoint.owner_pid == process_id
                    && (row.endpoint.local_address.port() == port || row.endpoint.remote_address.port() == port)
            }).map(|row| serde_json::json!({
                "owner_pid": row.endpoint.owner_pid, "state": row.endpoint.state,
                "local_address": row.endpoint.local_address, "remote_address": row.endpoint.remote_address,
                "row_index": row.row_index, "row_offset": row.row_offset,
                "raw_bytes": row.raw_bytes, "raw_dwords": row.raw_dwords,
            })).collect();
            serde_json::json!({
                "address_family": table.address_family, "table_class": table.table_class,
                "state_namespace": "MIB_TCP_STATE",
                "api_calls": table.api_calls.iter().map(|call| serde_json::json!({
                    "sizing_query": call.sizing_query, "supplied_bytes": call.supplied_bytes,
                    "reported_bytes": call.reported_bytes, "status": call.status,
                })).collect::<Vec<_>>(),
                "allocated_bytes": table.allocated_bytes, "returned_bytes": table.returned_bytes,
                "raw_header": table.raw_header, "row_count": table.row_count,
                "row_bytes": table.row_bytes, "table_offset": table.table_offset, "rows": rows,
            })
        }).collect()
    }

    fn table2_json(table: &yichen_postgres_win_spawn::TcpTable2Observation) -> serde_json::Value {
        serde_json::json!({
            "api": table.api,
            "address_family": table.address_family,
            "row_type": table.row_type,
            "state_namespace": "MIB_TCP_STATE",
            "result_kind": if table.unknown_reason.is_some() { "unknown" } else { "observed" },
            "unknown_reason": table.unknown_reason,
            "native_error": table.native_error,
            "row_bytes": table.row_bytes,
            "table_offset": table.table_offset,
            "sdk_field_offsets": table.field_offsets.iter().map(|(field, offset)| serde_json::json!({
                "field": field, "offset": offset,
            })).collect::<Vec<_>>(),
            "api_calls": table.api_calls.iter().map(|call| serde_json::json!({
                "sizing_query": call.sizing_query, "supplied_bytes": call.supplied_bytes,
                "reported_bytes": call.reported_bytes, "status": call.status,
            })).collect::<Vec<_>>(),
            "allocated_bytes": table.allocated_bytes,
            "returned_bytes": table.returned_bytes,
            "raw_header": table.raw_header,
            "row_count": table.row_count,
            "rows": table.rows.iter().map(|row| serde_json::json!({
                "owner_pid": row.endpoint.owner_pid, "state": row.endpoint.state,
                "local_address": row.endpoint.local_address, "remote_address": row.endpoint.remote_address,
                "row_index": row.row_index, "row_offset": row.row_offset,
                "raw_bytes": row.raw_bytes, "raw_dwords": row.raw_dwords,
            })).collect::<Vec<_>>(),
        })
    }

    fn read_owned_socket_states(
        listener: &TcpListener,
        client: &TcpStream,
        accepted: &TcpStream,
        phase: &str,
        started: Instant,
    ) -> serde_json::Value {
        let observation_started_us = started.elapsed().as_micros();
        let sockets = [
            ("listener", listener.as_socket()),
            ("client", client.as_socket()),
            ("accepted", accepted.as_socket()),
        ];
        let observations: Vec<serde_json::Value> = sockets.into_iter().map(|(role, socket)| {
            let observation = yichen_postgres_win_spawn::read_owned_tcp_socket_diagnostic(socket);
            serde_json::json!({
                "role": role,
                "acceptconn": {
                    "api": "getsockopt",
                    "option": "SO_ACCEPTCONN",
                    "result_kind": if observation.acceptconn.unknown.is_some() { "unknown" } else { "observed" },
                    "api_status": observation.acceptconn.api_status,
                    "supplied_bytes": observation.acceptconn.supplied_bytes,
                    "returned_bytes": observation.acceptconn.returned_bytes,
                    "raw_bool": observation.acceptconn.raw_acceptconn,
                    "listening": observation.acceptconn.listening,
                    "native_error": observation.acceptconn.native_error,
                    "unknown_reason": observation.acceptconn.unknown.map(|reason| reason.as_str()),
                },
                "tcp_info": {
                    "api": "WSAIoctl",
                    "control_code": "SIO_TCP_INFO",
                    "output_type": "TCP_INFO_v0",
                    "state_namespace": "TCPSTATE",
                    "result_kind": if observation.tcp_info.unknown.is_some() { "unknown" } else { "observed" },
                    "api_status": observation.tcp_info.api_status,
                    "version": observation.tcp_info.version,
                    "supplied_bytes": observation.tcp_info.supplied_bytes,
                    "returned_bytes": observation.tcp_info.returned_bytes,
                    "raw_state": observation.tcp_info.raw_tcpstate,
                    "state_name": observation.tcp_info.tcpstate_name,
                    "native_error": observation.tcp_info.native_error,
                    "unknown_reason": observation.tcp_info.unknown.map(|reason| reason.as_str()),
                },
            })
        }).collect();
        serde_json::json!({
            "phase": phase,
            "process_id": std::process::id(),
            "sockets": observations,
            "started_elapsed_us": observation_started_us,
            "finished_elapsed_us": started.elapsed().as_micros(),
        })
    }

    fn exchange_nonce(
        client: &mut TcpStream,
        accepted: &mut TcpStream,
        phase: &str,
        started: Instant,
    ) -> Result<serde_json::Value, String> {
        let exchange_started_us = started.elapsed().as_micros();
        let mut outbound = [0_u8; 16];
        let mut inbound = [0_u8; 16];
        getrandom::fill(&mut outbound).map_err(|error| error.to_string())?;
        getrandom::fill(&mut inbound).map_err(|error| error.to_string())?;
        let mut received = [0_u8; 16];
        client.write_all(&outbound).map_err(|error| format!("{phase} client nonce send: {error}"))?;
        accepted.read_exact(&mut received).map_err(|error| format!("{phase} accepted nonce receive: {error}"))?;
        if received != outbound {
            return Err(format!("{phase} client-to-accepted nonce mismatch"));
        }
        accepted.write_all(&inbound).map_err(|error| format!("{phase} accepted nonce send: {error}"))?;
        client.read_exact(&mut received).map_err(|error| format!("{phase} client nonce receive: {error}"))?;
        if received != inbound {
            return Err(format!("{phase} accepted-to-client nonce mismatch"));
        }
        Ok(serde_json::json!({
            "phase": phase,
            "nonce_bytes_each_direction": 16,
            "client_to_accepted_nonce": hex_nonce(&outbound),
            "accepted_to_client_nonce": hex_nonce(&inbound),
            "client_to_accepted_verified": true,
            "accepted_to_client_verified": true,
            "started_elapsed_us": exchange_started_us,
            "finished_elapsed_us": started.elapsed().as_micros(),
        }))
    }

    fn hex_nonce(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn write_fresh_json(path: &Path, value: &serde_json::Value) -> Result<(), String> {
        let bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
        if bytes.len() > SNAPSHOT_BYTES_LIMIT {
            return Err("diagnostic JSON exceeded its output bound".to_owned());
        }
        let mut file = fs::OpenOptions::new().create_new(true).write(true).open(path)
            .map_err(|error| format!("create fresh diagnostic JSON: {error}"))?;
        file.write_all(&bytes).map_err(|error| format!("write diagnostic JSON: {error}"))
    }
}
