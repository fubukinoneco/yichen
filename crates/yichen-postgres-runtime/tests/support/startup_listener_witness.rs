use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use yichen_postgres_runtime::BootstrapCredential;

const LOG_PATH: &str = "listener-witness/startup.json";
const LOG_LIMIT: u64 = 128 * 1024;
const LOCK_LIMIT: u64 = 4096;
const LOG_WAIT: Duration = Duration::from_secs(3);
const CONNECT_WAIT: Duration = Duration::from_millis(500);
const ADDRESS: &str = "127.0.0.1";
const PG_VERSION_NUM: u32 = 170_010;
const START_PREFIX: &str = "starting PostgreSQL 17.10";
const READY: &str = "database system is ready to accept connections";

pub(super) fn enable_logging(cluster: &Path) -> Result<(), String> {
    for relative in ["postmaster.pid", "current_logfiles", "listener-witness"] {
        if !matches!(fs::symlink_metadata(cluster.join(relative)), Err(error) if error.kind() == io::ErrorKind::NotFound)
        {
            return Err(format!("startup witness fixture is not fresh: {relative}"));
        }
    }
    let config = cluster.join("postgresql.conf");
    require_owned_file(&config)?;
    OpenOptions::new()
        .append(true)
        .open(config)
        .and_then(|mut file| {
            file.write_all(
                b"\n# Isolated startup witness: logging settings only\n\
                logging_collector = on\n\
                log_destination = 'jsonlog'\n\
                log_directory = 'listener-witness'\n\
                log_filename = 'startup.log'\n\
                log_rotation_age = 0\n\
                log_rotation_size = 0\n\
                log_min_messages = 'warning'\n\
                log_error_verbosity = 'verbose'\n\
                log_timezone = 'UTC'\n\
                lc_messages = 'C'\n",
            )?;
            file.sync_all()
        })
        .map_err(|error| format!("configure isolated startup logs: {error}"))
}

pub(super) fn observe(
    runtime: &Path,
    root: &Path,
    cluster: &Path,
    credential: &BootstrapCredential,
    pid: u32,
    port: u16,
    launch_started: SystemTime,
) -> Result<Value, String> {
    let identity = read_lock(cluster, pid, port)?;
    let sql = collect_sql(runtime, root, credential, port, identity.started_at)?;
    let not_before = epoch_seconds(launch_started)?;
    let not_after = epoch_seconds(SystemTime::now())?;
    if !(not_before..=not_after).contains(&identity.started_at) {
        return Err("postmaster.pid start time is outside the owned launch window".to_owned());
    }
    for (bound, field) in [
        (sql.server_version_num == PG_VERSION_NUM, "version"),
        (
            sql.server_addr == ADDRESS && sql.client_addr == ADDRESS && sql.server_port == port,
            "TCP endpoints",
        ),
        (sql.current_logfile == LOG_PATH, "active log path"),
        (
            same_owned_path(&sql.data_directory, cluster),
            "data directory",
        ),
        (
            same_owned_path(&sql.hba_file, &cluster.join("pg_hba.conf")),
            "HBA path",
        ),
        (
            parse_lock(&sql.lockfile, cluster, pid, port)? == identity,
            "authenticated lockfile",
        ),
    ] {
        if !bound {
            return Err(format!("authenticated witness mismatch: {field}"));
        }
    }
    validate_settings(&sql.settings, port)?;
    let scope = LogScope {
        pid,
        port,
        session_id: format!("{:x}.{pid:x}", identity.started_at),
        session_start: sql.session_start,
        postmaster_start: sql.postmaster_start,
        observed_at: sql.observed_at,
    };
    let events = read_startup_events(&cluster.join(LOG_PATH), &scope)?;
    let alternate_loopback_controls = check_alternate_loopbacks(port)?;
    if read_lock(cluster, pid, port)? != identity {
        return Err("owned postmaster identity changed during the witness".to_owned());
    }

    Ok(json!({
        "method": "postgres_17_10_complete_startup_log_and_authenticated_sql",
        "postmaster_pid": pid,
        "session_id": scope.session_id,
        "session_start": scope.session_start,
        "postmaster_start": scope.postmaster_start,
        "launch_window_epoch_seconds": [not_before, not_after],
        "tcp_listeners": [format!("{ADDRESS}:{port}")],
        "startup_events": events,
        "authenticated_loopback": true,
        "effective_listen_addresses": ADDRESS,
        "effective_listen_addresses_source": "command line",
        "alternate_loopback_controls": alternate_loopback_controls,
    }))
}

#[derive(Deserialize)]
struct SqlEvidence {
    server_version_num: u32,
    server_addr: String,
    client_addr: String,
    server_port: u16,
    current_logfile: String,
    data_directory: String,
    hba_file: String,
    lockfile: String,
    session_start: String,
    postmaster_start: String,
    observed_at: String,
    settings: BTreeMap<String, Setting>,
}

#[derive(Deserialize)]
struct Setting {
    value: String,
    source: String,
    pending_restart: bool,
}

const EXPECTED_SETTINGS: &[(&str, &str, &str)] = &[
    ("listen_addresses", ADDRESS, "command line"),
    ("unix_socket_directories", "", "default"),
    ("shared_preload_libraries", "", "default"),
    ("session_preload_libraries", "", "default"),
    ("local_preload_libraries", "", "default"),
    ("logging_collector", "on", "configuration file"),
    ("log_destination", "jsonlog", "configuration file"),
    ("log_directory", "listener-witness", "configuration file"),
    ("log_filename", "startup.log", "configuration file"),
    ("log_rotation_age", "0", "configuration file"),
    ("log_rotation_size", "0", "configuration file"),
    ("log_min_messages", "warning", "configuration file"),
    ("log_error_verbosity", "verbose", "configuration file"),
    ("log_timezone", "UTC", "configuration file"),
    ("lc_messages", "C", "configuration file"),
];

fn collect_sql(
    runtime: &Path,
    root: &Path,
    credential: &BootstrapCredential,
    port: u16,
    lock_start: u64,
) -> Result<SqlEvidence, String> {
    let setting_names = EXPECTED_SETTINGS
        .iter()
        .map(|(name, _, _)| format!("'{name}'"))
        .chain(std::iter::once("'port'".to_owned()))
        .collect::<Vec<_>>()
        .join(",");
    let query = format!(
        "SELECT pg_catalog.json_build_object(
            'server_version_num', current_setting('server_version_num')::int,
            'server_addr', host(inet_server_addr()), 'client_addr', host(inet_client_addr()),
            'server_port', inet_server_port(), 'current_logfile', pg_current_logfile('jsonlog'),
            'data_directory', current_setting('data_directory'), 'hba_file', current_setting('hba_file'),
            'lockfile', pg_read_file('postmaster.pid', 0, {LOCK_LIMIT}, false),
            'session_start', to_char(to_timestamp({lock_start}) AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') || ' UTC',
            'postmaster_start', to_char(pg_postmaster_start_time() AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.MS') || ' UTC',
            'observed_at', to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.MS') || ' UTC',
            'settings', (SELECT json_object_agg(name, json_build_object(
                'value', setting, 'source', source, 'pending_restart', pending_restart))
                FROM pg_catalog.pg_settings WHERE name IN ({setting_names})))"
    );
    let mut command = Command::new(runtime.join("bin/psql.exe"));
    // Do not consult user service, connection, psqlrc, or password-file configuration.
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().to_ascii_uppercase().starts_with("PG") {
            command.env_remove(key);
        }
    }
    command
        .current_dir(runtime.join("bin"))
        .args([
            "--no-psqlrc",
            "--no-password",
            "--tuples-only",
            "--no-align",
            "--dbname=postgres",
            "--set=ON_ERROR_STOP=1",
            "--host",
            ADDRESS,
            "--port",
        ])
        .arg(port.to_string())
        .arg("--username")
        .arg(credential.username())
        .arg("--command")
        .arg(query)
        .env("PGPASSWORD", credential.expose_secret());
    let output = super::bounded_diagnostic_output(command, root, "listener-witness-sql", LOG_WAIT)?;
    if !output.status.success() || output.stdout.len() > LOG_LIMIT as usize {
        return Err(format!(
            "authenticated witness SQL failed: {}",
            output.status
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("decode authenticated witness row: {error}"))
}

fn validate_settings(settings: &BTreeMap<String, Setting>, port: u16) -> Result<(), String> {
    let expected_port = port.to_string();
    for (name, value, source) in EXPECTED_SETTINGS.iter().copied().chain(std::iter::once((
        "port",
        expected_port.as_str(),
        "command line",
    ))) {
        if !settings.get(name).is_some_and(|setting| {
            setting.value == value && setting.source == source && !setting.pending_restart
        }) {
            return Err(format!("unexpected effective PostgreSQL setting: {name}"));
        }
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
struct LockIdentity {
    started_at: u64,
}

fn read_lock(cluster: &Path, pid: u32, port: u16) -> Result<LockIdentity, String> {
    let bytes = read_bounded(&cluster.join("postmaster.pid"), LOCK_LIMIT)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| "invalid UTF-8 in owned postmaster.pid")?;
    parse_lock(text, cluster, pid, port)
}

fn parse_lock(text: &str, cluster: &Path, pid: u32, port: u16) -> Result<LockIdentity, String> {
    let lines: Vec<_> = text.lines().collect();
    let [
        actual_pid,
        data_dir,
        started_at,
        actual_port,
        socket_dir,
        first_ip,
        _,
        status,
    ] = lines.as_slice()
    else {
        return Err("incomplete owned postmaster.pid".to_owned());
    };
    if !text.ends_with('\n')
        || actual_pid.parse::<u32>().ok() != Some(pid)
        || actual_port.parse::<u16>().ok() != Some(port)
        || !same_owned_path(data_dir, cluster)
        || !socket_dir.is_empty()
        || *first_ip != ADDRESS
        || status.trim_end() != "ready"
    {
        return Err(
            "unexpected PID, port, directory or readiness in owned postmaster.pid".to_owned(),
        );
    }
    let started_at = started_at
        .parse::<u64>()
        .map_err(|_| "invalid lockfile timestamp")?;
    Ok(LockIdentity { started_at })
}

fn same_owned_path(reported: &str, expected: &Path) -> bool {
    fn normalized(path: &str) -> String {
        let path = path.replace('/', "\\");
        if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{unc}");
        }
        path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned()
    }
    // Compare to the owned path without following any server-reported path.
    normalized(reported).eq_ignore_ascii_case(&normalized(&expected.to_string_lossy()))
}

fn epoch_seconds(time: SystemTime) -> Result<u64, String> {
    time.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| "invalid system wall clock".to_owned())
}

fn require_owned_file(path: &Path) -> Result<(), String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|error| format!("owned file metadata: {error}"))?;
    if !metadata.is_file()
        || metadata.file_attributes() & 0x400 != 0
        || path
            .canonicalize()
            .map_err(|error| format!("canonical owned file: {error}"))?
            != path
    {
        return Err("witness requires a regular file at its fresh owned path".to_owned());
    }
    Ok(())
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    require_owned_file(path)?;
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("read bounded witness file: {error}"))?;
    if bytes.len() as u64 > limit {
        return Err("witness file exceeded its size bound".to_owned());
    }
    Ok(bytes)
}

struct LogScope {
    pid: u32,
    port: u16,
    session_id: String,
    session_start: String,
    postmaster_start: String,
    observed_at: String,
}

#[derive(Deserialize)]
struct Record {
    pid: u32,
    session_id: String,
    session_start: String,
    timestamp: String,
    line_num: u64,
    backend_type: String,
    error_severity: String,
    file_name: String,
    func_name: String,
    message: String,
}

#[derive(Serialize)]
struct StartupEvents {
    starting: Event,
    listening: Event,
    ready: Event,
}

#[derive(Serialize)]
struct Event {
    line_num: u64,
    timestamp: String,
}

fn read_startup_events(path: &Path, scope: &LogScope) -> Result<StartupEvents, String> {
    let deadline = Instant::now() + LOG_WAIT;
    loop {
        if let Some(events) = validate_log(&read_bounded(path, LOG_LIMIT)?, scope)? {
            return Ok(events);
        }
        if Instant::now() >= deadline {
            return Err(
                "no complete PostgreSQL startup log segment within observation budget".to_owned(),
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn is_utc_millisecond(value: &str) -> bool {
    let format = b"0000-00-00 00:00:00.000 UTC";
    value.len() == format.len()
        && value.bytes().zip(format).all(|(byte, expected)| {
            if *expected == b'0' {
                byte.is_ascii_digit()
            } else {
                byte == *expected
            }
        })
}

fn validate_log(data: &[u8], scope: &LogScope) -> Result<Option<StartupEvents>, String> {
    let session_floor = scope
        .session_start
        .strip_suffix(" UTC")
        .map(|stamp| format!("{stamp}.000 UTC"))
        .ok_or("malformed postmaster session timestamp")?;
    if ![
        session_floor.as_str(),
        &scope.postmaster_start,
        &scope.observed_at,
    ]
    .into_iter()
    .all(is_utc_millisecond)
        || session_floor > scope.postmaster_start
        || scope.postmaster_start > scope.observed_at
    {
        return Err("invalid authenticated startup time interval".to_owned());
    }
    let expected_bind = format!(
        "listening on IPv4 address \"{ADDRESS}\", port {}",
        scope.port
    );
    let mut prior = session_floor;
    let mut next_line = 1;
    let (mut starting, mut listening, mut ready) = (None, None, None);
    for line in data.split_inclusive(|byte| *byte == b'\n') {
        if !line.ends_with(b"\n") {
            return Ok(None); // The logger may still be writing the last record.
        }
        let record: Record = serde_json::from_slice(line)
            .map_err(|error| format!("malformed PostgreSQL JSON log record: {error}"))?;
        let bind_event =
            record.func_name == "ListenServerPort" || record.message.starts_with("listening on ");
        let start_event = record.message.starts_with("starting PostgreSQL");
        let ready_event = record
            .message
            .starts_with("database system is ready to accept");
        if record.pid != scope.pid {
            if bind_event || start_event || ready_event || record.backend_type == "postmaster" {
                return Err("startup event from an unexpected postmaster".to_owned());
            }
            continue;
        }
        // JSON line_num is allocated per process before write. Require the full
        // sequence, not merely a positive line amid possibly omitted listeners.
        if record.session_id != scope.session_id
            || record.session_start != scope.session_start
            || record.backend_type != "postmaster"
            || record.line_num != next_line
            || !is_utc_millisecond(&record.timestamp)
            || record.timestamp < prior
        {
            return Err("postmaster log identity, time, or sequence changed".to_owned());
        }
        next_line += 1;
        prior.clone_from(&record.timestamp);
        let event = Event {
            line_num: record.line_num,
            timestamp: record.timestamp,
        };

        if bind_event {
            // REL_17_10 pqcomm.c logs each success after bind and listen, just
            // before appending that fd to the postmaster's ListenSockets array.
            if starting.is_none()
                || listening.is_some()
                || ready.is_some()
                || record.message != expected_bind
                || record.error_severity != "LOG"
                || record.func_name != "ListenServerPort"
                || record.file_name != "pqcomm.c"
                || event.timestamp > scope.postmaster_start
            {
                return Err(
                    "unexpected, incomplete, or additional PostgreSQL listener event".to_owned(),
                );
            }
            listening = Some(event);
        } else if start_event {
            if starting.is_some()
                || !record
                    .message
                    .strip_prefix(START_PREFIX)
                    .is_some_and(|suffix| suffix.starts_with(' ') || suffix.starts_with(','))
                || record.func_name != "PostmasterMain"
                || record.file_name != "postmaster.c"
                || record.error_severity != "LOG"
                || event.timestamp > scope.postmaster_start
            {
                return Err("invalid or duplicate PostgreSQL startup event".to_owned());
            }
            starting = Some(event);
        } else if ready_event {
            if listening.is_none()
                || ready.is_some()
                || record.message != READY
                || record.func_name != "process_pm_child_exit"
                || record.file_name != "postmaster.c"
                || record.error_severity != "LOG"
                || event.timestamp < scope.postmaster_start
                || event.timestamp > scope.observed_at
            {
                return Err("invalid or duplicate PostgreSQL readiness event".to_owned());
            }
            ready = Some(event);
        } else if matches!(
            record.error_severity.as_str(),
            "WARNING" | "ERROR" | "FATAL" | "PANIC"
        ) {
            return Err(format!(
                "unexpected postmaster {} in witness log",
                record.error_severity
            ));
        }
    }
    Ok(match (starting, listening, ready) {
        (Some(starting), Some(listening), Some(ready)) => Some(StartupEvents {
            starting,
            listening,
            ready,
        }),
        _ => None,
    })
}

pub(super) fn require_not_accepted(endpoint: SocketAddr) -> Result<io::ErrorKind, String> {
    match TcpStream::connect_timeout(&endpoint, CONNECT_WAIT) {
        Err(error) => Ok(error.kind()),
        Ok(_) => Err(format!("unexpected TCP acceptance on {endpoint}")),
    }
}

fn check_alternate_loopbacks(port: u16) -> Result<Vec<Value>, String> {
    let mut probes = Vec::new();
    let mut calibrated = false;
    for ip in [
        IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ] {
        let endpoint = SocketAddr::new(ip, port);
        let control = match TcpListener::bind(SocketAddr::new(ip, 0)) {
            Ok(control) => control,
            Err(error)
                if error.kind() == io::ErrorKind::AddrNotAvailable
                    || error.raw_os_error() == Some(10047) =>
            {
                // WSAEAFNOSUPPORT or nonconfigured alternate address.
                probes
                    .push(json!({"candidate_endpoint": endpoint, "result": "control_unavailable"}));
                continue;
            }
            Err(error) => return Err(format!("bind alternate loopback control {ip}: {error}")),
        };
        let control_error = |error| format!("alternate loopback control {ip}: {error}");
        let target = control.local_addr().map_err(control_error)?;
        if target.ip() != ip || target.port() == port {
            return Err(
                "alternate loopback control did not acquire a distinct endpoint".to_owned(),
            );
        }
        control.set_nonblocking(true).map_err(control_error)?;
        let client = TcpStream::connect_timeout(&target, CONNECT_WAIT).map_err(control_error)?;
        let (server, peer) = control.accept().map_err(control_error)?;
        if server.local_addr().map_err(control_error)? != target
            || client.local_addr().map_err(control_error)? != peer
        {
            return Err("mismatched acceptance endpoints in alternate loopback control".to_owned());
        }
        // A timeout is not a refusal or evidence of listener scope. This
        // supplementary check rejects acceptance; the full log proves scope.
        let result = match require_not_accepted(endpoint)? {
            io::ErrorKind::ConnectionRefused => "refused",
            io::ErrorKind::TimedOut => "timed_out_inconclusive",
            error => return Err(format!("{endpoint}: unexpected TCP probe error: {error:?}")),
        };
        calibrated = true;
        probes.push(json!({"candidate_endpoint": endpoint, "accepted_control_endpoint": target, "result": result}));
    }
    if !calibrated {
        return Err("no alternate local address was available for a live control".to_owned());
    }
    Ok(probes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> LogScope {
        LogScope {
            pid: 1234,
            port: 5432,
            session_id: "6a378b00.4d2".to_owned(),
            session_start: "2026-11-16 12:30:00 UTC".to_owned(),
            postmaster_start: "2026-11-16 12:30:00.046 UTC".to_owned(),
            observed_at: "2026-11-16 12:30:01.334 UTC".to_owned(),
        }
    }

    fn record(number: u64, milliseconds: u64, file: &str, func: &str, message: &str) -> Value {
        let scope = scope();
        json!({
            "pid": scope.pid, "session_id": scope.session_id, "session_start": scope.session_start,
            "timestamp": format!("2026-11-16 12:30:00.{milliseconds:03} UTC"), "line_num": number,
            "backend_type": "postmaster", "error_severity": "LOG", "file_name": file,
            "func_name": func, "message": message,
        })
    }

    fn good_records() -> Vec<Value> {
        vec![
            record(
                1,
                12,
                "postmaster.c",
                "PostmasterMain",
                "ending log output to stderr",
            ),
            record(
                2,
                12,
                "postmaster.c",
                "PostmasterMain",
                "starting PostgreSQL 17.10 on Windows",
            ),
            record(
                3,
                14,
                "pqcomm.c",
                "ListenServerPort",
                "listening on IPv4 address \"127.0.0.1\", port 5432",
            ),
            record(4, 87, "postmaster.c", "process_pm_child_exit", READY),
        ]
    }

    fn as_log(records: &[Value]) -> Vec<u8> {
        let mut log = Vec::new();
        for record in records {
            serde_json::to_writer(&mut log, record).expect("encode log record");
            log.push(b'\n');
        }
        log
    }

    fn passes(log: &[u8]) -> bool {
        matches!(validate_log(log, &scope()), Ok(Some(_)))
    }

    #[test]
    fn listener_witness_accepts_only_complete_owned_startup_sequence() {
        let records = good_records();
        assert!(passes(&as_log(&records)));
        for row in 0..records.len() {
            let mut missing = records.clone();
            missing.remove(row);
            assert!(!passes(&as_log(&missing)), "missing row {row}");
        }
        let mut truncated = as_log(&records);
        truncated.truncate(truncated.len() - 3);
        assert!(!passes(&truncated));
        let mut malformed = as_log(&records);
        malformed.extend_from_slice(b"{\"not_complete\":\n");
        assert!(!passes(&malformed));
    }

    #[test]
    fn listener_witness_rejects_wrong_missing_or_duplicated_identity_and_events() {
        let records = good_records();
        for (field, value) in [
            ("pid", json!(5678)),
            ("session_id", json!("0.4d2")),
            ("line_num", json!(4)),
            ("session_start", json!("2026-11-16 12:31:00 UTC")),
            ("timestamp", json!("2026-11-16 12:30:00.047 UTC")),
            ("file_name", json!("unrelated.c")),
            ("func_name", json!("other_source")),
        ] {
            let mut wrong = records.clone();
            wrong[2][field] = value;
            assert!(!passes(&as_log(&wrong)), "wrong {field}");
            wrong[2].as_object_mut().expect("record").remove(field);
            assert!(!passes(&as_log(&wrong)), "missing {field}");
        }
        let duplicate_pid = String::from_utf8(as_log(&records))
            .expect("fixture UTF-8")
            .replacen("\"pid\":1234", "\"pid\":1234,\"pid\":1234", 1);
        assert!(!passes(duplicate_pid.as_bytes()));

        for row in 1..records.len() {
            let mut duplicate = records.clone();
            duplicate.insert(row, records[row].clone());
            for (number, record) in duplicate.iter_mut().enumerate() {
                record["line_num"] = json!(number + 1);
            }
            assert!(!passes(&as_log(&duplicate)), "duplicate event {row}");
        }
    }

    #[test]
    fn listener_witness_rejects_additional_wrong_address_family_wildcard_and_port() {
        for (family, address, port) in [
            ("IPv4", "0.0.0.0", 5432),
            ("IPv4", "192.0.2.17", 5432),
            ("IPv4", "127.0.0.2", 5432),
            ("IPv4", "127.0.0.1", 5433),
            ("IPv6", "::", 5432),
            ("IPv6", "::1", 5432),
            ("IPv6", "::ffff:127.0.0.1", 5432),
            ("unknown", "127.0.0.1", 5432),
        ] {
            let mut records = good_records();
            records[3]["line_num"] = json!(5);
            records.insert(
                3,
                record(
                    4,
                    15,
                    "pqcomm.c",
                    "ListenServerPort",
                    &format!("listening on {family} address \"{address}\", port {port}"),
                ),
            );
            assert!(
                !passes(&as_log(&records)),
                "extra listener {family} {address}:{port}"
            );
        }
        for message in [
            "listening on Unix socket \"/tmp/fake\"",
            "unrecognized bind event",
            "could not bind IPv6 address \"::\"",
        ] {
            let mut records = good_records();
            records[2]["message"] = json!(message);
            assert!(
                !passes(&as_log(&records)),
                "invalid binding record {message}"
            );
        }
    }
}
