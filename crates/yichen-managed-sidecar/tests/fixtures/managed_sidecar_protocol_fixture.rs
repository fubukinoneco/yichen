//! Minimal stdio sidecar used only by the managed-sidecar integration tests.
//!
//! This fixture deliberately has no crate dependencies so the integration test can
//! compile it into an isolated temporary runtime with `rustc`.

use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

const HELLO_ACCEPTED: &str = concat!(
    "{\"type\":\"hello_accepted\",\"protocol_version\":3,",
    "\"max_frame_bytes\":4194304,\"max_request_bytes\":2097152,",
    "\"max_result_bytes\":4194304,\"max_in_flight\":4}"
);
const COUNTER_FILE: &str = "fixture-spawn-count.txt";

struct FixtureArguments {
    data_root: PathBuf,
    plan: String,
    delay: Duration,
    ready_exit_after: Duration,
    worker_mode: String,
    incident_id: Option<String>,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("fixture_error:{error}");
        std::process::exit(2);
    }
}

fn run() -> Result<(), String> {
    let arguments = FixtureArguments::from_environment()?;
    let spawn_number = increment_spawn_counter(&arguments.data_root)?;
    let behavior = select_behavior(&arguments.plan, spawn_number)?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = BufReader::new(stdin.lock());
    let mut output = BufWriter::new(stdout.lock());

    let hello = read_frame(&mut input)?;
    require_frame_type(&hello, "hello")?;

    match behavior.as_str() {
        "staged_ready" | "staged_failed" | "staged_stuck" => {
            write_hello_accepted(&mut output)?;
            let started = Instant::now();
            let mut first = true;
            loop {
                let frame = read_frame(&mut input)?;
                if frame.contains("\"type\":\"shutdown\"") {
                    return Ok(());
                }
                require_frame_type(&frame, "request")?;
                let request_id = json_string_field(&frame, "request_id")
                    .ok_or_else(|| "missing request id".to_owned())?;
                let status =
                    if first || behavior == "staged_stuck" || started.elapsed() < arguments.delay {
                        "starting"
                    } else if behavior == "staged_failed" {
                        "failed"
                    } else {
                        "ready"
                    };
                first = false;
                write_frame(
                    &mut output,
                    &format!(
                        "{{\"type\":\"result\",\"protocol_version\":3,\"request_id\":\"{request_id}\",\"sequence\":0,\"payload\":{{\"status\":\"{status}\",\"protocol\":\"fixture.sidecar.v1\",\"diagnostic_code\":\"llm.workbench.bootstrap_failed\"}}}}"
                    ),
                )?;
            }
        }
        "no_hello" => {
            // The manager must actively terminate this child after its auth deadline.
            thread::sleep(Duration::from_secs(300));
            Ok(())
        }
        "delay_hello" => {
            thread::sleep(arguments.delay);
            write_hello_accepted(&mut output)?;
            serve_health_requests(&mut input, &mut output, None)
        }
        "delay_health" => {
            write_hello_accepted(&mut output)?;
            serve_health_requests(&mut input, &mut output, Some(arguments.delay))
        }
        "ready" => {
            write_hello_accepted(&mut output)?;
            serve_health_requests(&mut input, &mut output, None)
        }
        "nested-workbench-check" => {
            write_hello_accepted(&mut output)?;
            serve_nested_workbench_checks(&mut input, &mut output)
        }
        "priority" | "sequence" | "shared-first" | "shared-failed"
        | "post-upgrade-ready" | "post-upgrade-fault" => {
            write_hello_accepted(&mut output)?;
            serve_priority_requests(&mut input, &mut output, &behavior, &arguments)
        }
        "timeout-rebind" | "delay_hello_and_health" | "delay_hello_with_requests" => {
            if behavior != "timeout-rebind" {
                thread::sleep(arguments.delay);
            }
            write_hello_accepted(&mut output)?;
            let health_delay = (behavior == "delay_hello_and_health").then_some(arguments.delay);
            serve_timeout_rebind_requests(&mut input, &mut output, health_delay)
        }
        "ready_exit" => {
            write_hello_accepted(&mut output)?;
            let exit_after = arguments.ready_exit_after;
            thread::spawn(move || {
                thread::sleep(exit_after);
                std::process::exit(0);
            });
            serve_health_requests(&mut input, &mut output, None)
        }
        other => Err(format!("unknown fixture behavior: {other}")),
    }
}

impl FixtureArguments {
    fn from_environment() -> Result<Self, String> {
        let mut data_root = None;
        let mut plan = None;
        let mut delay = None;
        let mut ready_exit_after = None;
        let mut worker_mode = None;
        let mut incident_id = None;
        let mut values = env::args_os().skip(1);
        while let Some(name) = values.next() {
            let Some(name) = name.to_str() else {
                continue;
            };
            match name {
                "--data-root" => {
                    data_root = Some(PathBuf::from(
                        values
                            .next()
                            .ok_or_else(|| "missing data root".to_owned())?,
                    ));
                }
                "--fixture-plan" | "--dependency-snapshot" => {
                    plan = Some(
                        values
                            .next()
                            .ok_or_else(|| "missing fixture plan".to_owned())?
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
                "--fixture-delay-ms" => {
                    delay = Some(parse_duration(
                        values
                            .next()
                            .ok_or_else(|| "missing fixture delay".to_owned())?,
                    )?);
                }
                "--fixture-ready-exit-ms" => {
                    ready_exit_after = Some(parse_duration(
                        values
                            .next()
                            .ok_or_else(|| "missing ready exit delay".to_owned())?,
                    )?);
                }
                "--worker-mode" | "--incident-id" => {
                    let value = values.next().ok_or_else(|| format!("missing {name} value"))?
                        .to_string_lossy().into_owned();
                    if name == "--worker-mode" {
                        worker_mode = Some(value);
                    } else {
                        incident_id = Some(value);
                    }
                }
                _ => {}
            }
        }
        Ok(Self {
            data_root: data_root.ok_or_else(|| "data root was not provided".to_owned())?,
            plan: plan.ok_or_else(|| "fixture plan was not provided".to_owned())?,
            delay: delay.unwrap_or_default(),
            ready_exit_after: ready_exit_after.unwrap_or_else(|| Duration::from_millis(500)),
            worker_mode: worker_mode.unwrap_or_else(|| "normal".to_owned()),
            incident_id,
        })
    }
}

fn parse_duration(value: std::ffi::OsString) -> Result<Duration, String> {
    value
        .to_string_lossy()
        .parse::<u64>()
        .map(Duration::from_millis)
        .map_err(|_| "fixture duration is invalid".to_owned())
}

fn increment_spawn_counter(data_root: &PathBuf) -> Result<usize, String> {
    fs::create_dir_all(data_root).map_err(|error| format!("create data root: {error}"))?;
    let path = data_root.join(COUNTER_FILE);
    let previous = match fs::read_to_string(&path) {
        Ok(value) => value
            .trim()
            .parse::<usize>()
            .map_err(|_| "fixture counter is invalid".to_owned())?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(error) => return Err(format!("read fixture counter: {error}")),
    };
    let next = previous.saturating_add(1);
    fs::write(&path, next.to_string())
        .map_err(|error| format!("write fixture counter: {error}"))?;
    Ok(next)
}

fn select_behavior(plan: &str, spawn_number: usize) -> Result<String, String> {
    let behaviors = plan
        .split(',')
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    let Some(last) = behaviors.last().copied() else {
        return Err("fixture plan is empty".to_owned());
    };
    Ok(behaviors
        .get(spawn_number.saturating_sub(1))
        .copied()
        .unwrap_or(last)
        .to_owned())
}

fn read_frame(input: &mut BufReader<io::StdinLock<'_>>) -> Result<String, String> {
    let mut frame = String::new();
    let count = input
        .read_line(&mut frame)
        .map_err(|error| format!("read frame: {error}"))?;
    if count == 0 {
        return Err("stdin closed".to_owned());
    }
    Ok(frame)
}

fn require_frame_type(frame: &str, expected: &str) -> Result<(), String> {
    frame
        .contains(&format!("\"type\":\"{expected}\""))
        .then_some(())
        .ok_or_else(|| format!("expected {expected} frame"))
}

fn write_hello_accepted(output: &mut BufWriter<io::StdoutLock<'_>>) -> Result<(), String> {
    write_frame(output, HELLO_ACCEPTED)
}

fn serve_health_requests(
    input: &mut BufReader<io::StdinLock<'_>>,
    output: &mut BufWriter<io::StdoutLock<'_>>,
    mut first_health_delay: Option<Duration>,
) -> Result<(), String> {
    loop {
        let frame = read_frame(input)?;
        if frame.contains("\"type\":\"shutdown\"") {
            return Ok(());
        }
        require_frame_type(&frame, "request")?;
        if !frame.contains("\"operation\":\"system.health\"") {
            return Err("expected system.health request".to_owned());
        }
        if let Some(delay) = first_health_delay.take() {
            thread::sleep(delay);
        }
        let request_id = json_string_field(&frame, "request_id")
            .ok_or_else(|| "health request id was not provided".to_owned())?;
        write_health_result(output, request_id)?;
    }
}

fn json_string_field<'a>(frame: &'a str, field: &str) -> Option<&'a str> {
    let marker = format!("\"{field}\":\"");
    let remainder = frame.get(frame.find(&marker)? + marker.len()..)?;
    let end = remainder.find('"')?;
    (!remainder[..end].contains('\\')).then_some(&remainder[..end])
}

fn serve_nested_workbench_checks(
    input: &mut BufReader<io::StdinLock<'_>>,
    output: &mut BufWriter<io::StdoutLock<'_>>,
) -> Result<(), String> {
    const SCOPE: &str = r#"{"owner_person_id":"p","subject_id":"u","workspace_id":"w","identity_epoch":"e","project_id":"project","conversation_id":"target","owner_epoch":0}"#;
    let mut serial = 0;
    loop {
        let frame = read_frame(input)?;
        if frame.contains(r#""type":"shutdown""#) { return Ok(()); }
        let id = json_string_field(&frame, "request_id").ok_or("missing request id")?;
        match json_string_field(&frame, "operation") {
            Some("system.health") => write_health_result(output, id)?,
            Some("host.workbench.furnace.check") if id.starts_with("private-furnace-") => {
                let attempt = json_string_field(&frame, "attempt_id").ok_or("missing attempt id")?;
                let mut allowed = true;
                // A plain control does not need these callbacks. The scheduled authority
                // and the frozen disclosures are checked serially before a wire send.
                let mut checks = Vec::new();
                if attempt.starts_with("scheduled") {
                    checks.push(("conversation-framework-schedule-effect", "conversation.framework.schedule.effect.current",
                        "{}".to_owned(), r#""current":true"#));
                }
                if attempt.starts_with("child-skill-") {
                    let pin = "a".repeat(64);
                    checks.push(("llm-workbench-sequence-skill", "llm.workbench.sequence.skill",
                        format!(r#"{{"kind":"check","scope":{SCOPE},"pin":{{"package_id":"beichen.notes.organize","version":"1.1.0","content_pin":"{pin}"}}}}"#),
                        r#""revision":17"#));
                } else if attempt == "ineligible-effect" {
                    checks.push(("llm-workbench-conversation-browser", "llm.workbench.tool_packages.call",
                        format!(r#"{{"kind":"attempt","conversation_scope":{SCOPE}}}"#), r#""executed":true"#));
                } else if attempt != "plain-control" {
                    for resource in ["schedule", "guide"] {
                        checks.push(("conversation.framework.sequence_control.access", "conversation.framework.sequence_control.access",
                            format!(r#"{{"resource":"{resource}","scope":{SCOPE}}}"#), r#""revision":17"#));
                    }
                    checks.push(("llm-workbench-conversation-browser", "llm.workbench.tool_packages.call",
                        format!(r#"{{"kind":"sequence_visibility","kind_group":"engineering","conversation_scope":{SCOPE}}}"#),
                        r#""availability_revision":17"#));
                    checks.push(("llm-workbench-sequence-skill", "llm.workbench.sequence.skill",
                        format!(r#"{{"kind":"offer","scope":{SCOPE}}}"#), r#""offers":[]"#));
                    checks.push(("llm-workbench-sequence-mcp", "llm.workbench.sequence.mcp",
                        format!(r#"{{"kind":"offer","scope":{SCOPE},"package_id":null}}"#), r#""offers":[]"#));
                }
                for (parent, op, body, expected) in checks {
                    serial += 1;
                    let callback = format!("fixture-nested-{serial}");
                    write_frame(output, &format!(r#"{{"type":"host_request","protocol_version":3,"parent_request_id":"{parent}","operation":"{op}","gateway_request_id":"{callback}","payload":{body}}}"#))?;
                    let response = read_frame(input)?;
                    if response.contains(r#""type":"shutdown""#) { return Ok(()); }
                    if json_string_field(&response, "gateway_request_id") != Some(callback.as_str()) {
                        return Err("reply did not belong to this nested check".into());
                    }
                    if !response.contains(r#""type":"host_result""#) || !response.contains(expected) {
                        allowed = false;
                        break;
                    }
                }
                write_frame(output, &format!(r#"{{"type":"result","protocol_version":3,"request_id":"{id}","sequence":0,"payload":{{"allowed":{allowed}}}}}"#))?;
            }
            _ => return Err("unexpected nested-check operation".into()),
        }
    }
}

fn serve_priority_requests(
    input: &mut BufReader<io::StdinLock<'_>>,
    output: &mut BufWriter<io::StdoutLock<'_>>,
    behavior: &str,
    arguments: &FixtureArguments,
) -> Result<(), String> {
    let supervised = behavior != "priority";
    let first_shared = behavior != "sequence";
    let upgrade_fixture = matches!(behavior, "post-upgrade-ready" | "post-upgrade-fault");
    let worker_mode = if upgrade_fixture { arguments.worker_mode.as_str() } else { "normal" };
    let incident = arguments.incident_id.as_ref().filter(|_| upgrade_fixture)
        .map_or_else(|| "null".to_owned(), |id| format!("\"{id}\""));
    let (protocol, contract) = if first_shared {
        ("beichen-sidecar-bootstrap.v2", "beichen.supervised.v1")
    } else {
        ("fixture.sidecar.v1", "fixture.supervised.v1")
    };
    let mut ordinary = None::<String>;
    let mut late_sequence = None::<String>;
    let mut furnace_reads = Vec::new();
    let mut runtime_state = "awaiting_data";
    let mut worker_generation = 0u64;
    let mut data_generation = String::new();
    let mut shared_observed = false;
    loop {
        let frame = read_frame(input)?;
        if frame.contains("\"type\":\"shutdown\"") {
            return Ok(());
        }
        if frame.contains("\"type\":\"host_result\"") && frame.contains("\"gateway_request_id\":\"furnace-read-") {
            continue;
        }
        require_frame_type(&frame, "request")?;
        let id = json_string_field(&frame, "request_id").ok_or("missing request id")?;
        match json_string_field(&frame, "operation") {
            Some("system.health") if supervised => {
                if runtime_state == "activating" && shared_observed && behavior == "shared-failed" {
                    runtime_state = "start_failed";
                }
                if runtime_state == "awaiting_grant" && worker_mode == "normal" && behavior == "post-upgrade-fault" {
                    runtime_state = "start_failed";
                } else if runtime_state == "activating" && shared_observed && behavior == "post-upgrade-ready" {
                    runtime_state = "ready";
                }
                let ready = runtime_state == "ready";
                let effects_open = ready || runtime_state == "activating";
                let shared = worker_mode == "normal" && effects_open;
                let status = if ready { "ready" } else { "core_ready" };
                let gate = if effects_open { "open" } else if runtime_state == "start_failed" { "cancelled" } else { "closed" };
                let progress = match runtime_state { "start_failed" => 3, "ready" if upgrade_fixture => 3, "ready" | "activating" => 2, "awaiting_grant" => 1, _ => 0 };
                let diagnostic = if runtime_state == "start_failed" && upgrade_fixture {
                    r#""beichen.fixture_profile_fault""#
                } else { "null" };
                let generation = if runtime_state == "awaiting_data" {
                    r#","worker_generation":null,"data_generation":null"#.to_owned()
                } else {
                    format!(r#","worker_generation":{worker_generation},"data_generation":"{data_generation}""#)
                };
                let enforced = runtime_state != "awaiting_data";
                write_frame(output, &format!(
                    r#"{{"type":"result","protocol_version":3,"request_id":"{id}","sequence":0,"payload":{{"status":"{status}","protocol":"{protocol}","bootstrap_contract":"{contract}","worker_mode":"{worker_mode}","runtime_state":"{runtime_state}","stage":"fixture","progress_sequence":{progress},"incident_id":{incident},"diagnostic_code":{diagnostic},"effects_gate_enforced":{enforced},"effects_gate_state":"{gate}","shared_services_ready":{shared}{generation}}}}}"#,
                ))?;
                shared_observed |= shared;
            }
            Some("system.health") => write_health_result(output, id)?,
            Some("system.bootstrap_control") if supervised => {
                let command = json_string_field(&frame, "command").ok_or("bootstrap command missing")?;
                match (command, runtime_state) {
                    ("begin_load", "awaiting_data") => {
                        let digits: String = frame.split_once("\"worker_generation\":").ok_or("worker generation missing")?.1
                            .chars().take_while(char::is_ascii_digit).collect();
                        worker_generation = digits.parse().map_err(|_| "worker generation invalid")?;
                        data_generation = json_string_field(&frame, "data_generation")
                            .ok_or("data generation missing")?.to_owned();
                        runtime_state = "awaiting_grant";
                    }
                    ("grant_effects", "awaiting_grant") => runtime_state = if first_shared && worker_mode == "normal" { "activating" } else { "ready" },
                    _ => return Err("unexpected supervised fixture state".to_owned()),
                }
                write_frame(output, &format!(
                    r#"{{"type":"result","protocol_version":3,"request_id":"{id}","sequence":0,"payload":{{"contract":"managed-sidecar.bootstrap-control.v1","accepted":true,"command":"{command}","worker_generation":{worker_generation},"runtime_state":"{runtime_state}"}}}}"#,
                ))?;
            }
            Some("beichen.channels.fence") if (runtime_state == "activating") && id.starts_with("private-beichen-channel-fence-") => {
                write_frame(output, &format!(r#"{{"type":"result","protocol_version":3,"request_id":"{id}","sequence":0,"payload":{{"catalog_revision":1,"channel_grants":{{}},"search_revision":0,"search_grant":null}}}}"#))?;
            }
            Some("beichen.connector_ingress_host.install") if upgrade_fixture && runtime_state == "ready" => {
                write_frame(output, &format!(r#"{{"type":"result","protocol_version":3,"request_id":"{id}","sequence":0,"payload":{{"installed":true}}}}"#))?;
            }
            Some("frontend.embed_info") if upgrade_fixture && runtime_state == "ready" => {
                write_frame(output, &format!(r#"{{"type":"result","protocol_version":3,"request_id":"{id}","sequence":0,"payload":{{}}}}"#))?;
            }
            Some("fixture.waiting") => {
                ordinary = Some(id.to_owned());
                write_frame(output, &format!(r#"{{"type":"event","protocol_version":3,"request_id":"{id}","sequence":0,"event":"status","payload":{{"waiting":true}}}}"#))?;
            }
            Some("host.beichen.channels.state") => {
                let digits: String = frame.split_once("\"state_revision\":").ok_or("revision missing")?.1
                    .chars().take_while(char::is_ascii_digit).collect();
                let revision: u64 = digits.parse().map_err(|_| "revision invalid")?;
                if revision == 4 {
                    continue;
                }
                write_frame(output, &format!(r#"{{"type":"result","protocol_version":3,"request_id":"{id}","sequence":0,"payload":{{"state_revision":{revision}}}}}"#))?;
                if revision == 3 {
                    if let Some(ordinary) = ordinary.take() {
                        write_frame(output, &format!(r#"{{"type":"result","protocol_version":3,"request_id":"{ordinary}","sequence":1,"payload":{{"finished":true}}}}"#))?;
                    }
                }
            }
            Some("host.workbench.sequence.read") => late_sequence = Some(id.to_owned()),
            Some("furnace.private.read") if id.starts_with("private-furnace-") => {
                let cursor = if frame.contains("\"cursor\":7") { 7 } else { 9 };
                furnace_reads.push((id.to_owned(), cursor));
                write_frame(output, &format!(r#"{{"type":"host_request","protocol_version":3,"parent_request_id":"beichen-native-furnace-authority","gateway_request_id":"furnace-read-{cursor}","operation":"host.furnace.check","payload":{{"cursor":{cursor}}}}}"#))?;
            }
            Some("furnace.private.submit") if id.starts_with("private-furnace-") => {
                write_frame(output, &format!(r#"{{"type":"failure","protocol_version":3,"request_id":"{id}","sequence":0,"retryable":true,"code":"sidecar.furnace_concurrency_limit_reached"}}"#))?;
            }
            Some("furnace.private.cancel") if id.starts_with("private-furnace-") => {
                write_frame(output, &format!(r#"{{"type":"result","protocol_version":3,"request_id":"{id}","sequence":0,"payload":{{"cancel_requested":true}}}}"#))?;
                for (late, cursor) in furnace_reads.drain(..).rev() {
                    write_frame(output, &format!(r#"{{"type":"result","protocol_version":3,"request_id":"{late}","sequence":0,"payload":{{"cursor":{cursor}}}}}"#))?;
                }
                if let Some(ordinary) = ordinary.take() {
                    write_frame(output, &format!(r#"{{"type":"result","protocol_version":3,"request_id":"{ordinary}","sequence":1,"payload":{{"finished":true}}}}"#))?;
                }
            }
            Some("host.workbench.sequence.discover") => {
                if let Some(late) = late_sequence.take() {
                    write_frame(output, &format!(
                        r#"{{"type":"result","protocol_version":3,"request_id":"{late}","sequence":0,"payload":{{"state":"late"}}}}"#,
                    ))?;
                }
                write_frame(output, &format!(
                    r#"{{"type":"result","protocol_version":3,"request_id":"{id}","sequence":0,"payload":{{"state":"available"}}}}"#,
                ))?;
            }
            Some("host.workbench.sequence.cancel") => {
                write_frame(output, &format!(
                    r#"{{"type":"result","protocol_version":3,"request_id":"{id}","sequence":0,"payload":{{"state":"absent"}}}}"#,
                ))?;
                if let Some(ordinary) = ordinary.take() {
                    write_frame(output, &format!(
                        r#"{{"type":"result","protocol_version":3,"request_id":"{ordinary}","sequence":1,"payload":{{"finished":true}}}}"#,
                    ))?;
                }
            }
            _ => return Err("unexpected priority fixture operation".to_owned()),
        }
    }
}

fn serve_timeout_rebind_requests(
    input: &mut BufReader<io::StdinLock<'_>>,
    output: &mut BufWriter<io::StdoutLock<'_>>,
    health_delay: Option<Duration>,
) -> Result<(), String> {
    let mut stalled = None::<String>;
    let mut model_read = None::<String>;
    let mut route_read = None::<String>;
    let mut catalog_revision = None;
    loop {
        let frame = read_frame(input)?;
        match json_string_field(&frame, "type") {
            Some("shutdown") => return Ok(()),
            Some("cancel") => {
                let id = json_string_field(&frame, "request_id").ok_or("missing cancel id")?;
                if stalled.as_deref() != Some(id) {
                    return Err("unexpected cancel id".into());
                }
                // Acknowledge the cancel without sending a terminal result.
                write_frame(output, &format!(r#"{{"type":"cancel_accepted","protocol_version":3,"request_id":"{id}","accepted":true}}"#))?;
                write_frame(output, &format!(r#"{{"type":"event","protocol_version":3,"request_id":"{id}","sequence":1,"event":"status","payload":{{"cancel_seen":true}}}}"#))?;
                continue;
            }
            kind @ Some("host_result" | "host_failure") => {
                let id = route_read.take().ok_or("unsolicited host reply")?;
                let callback = format!("fixed-{id}");
                if json_string_field(&frame, "gateway_request_id") != Some(callback.as_str()) {
                    return Err("reply did not belong to the fixed route probe".into());
                }
                let outcome = if kind == Some("host_result") {
                    json_string_field(&frame, "fixture_generation").ok_or("missing generation")?
                } else {
                    json_string_field(&frame, "code").ok_or("missing host failure code")?
                };
                write_timeout_read_result(output, &id, &format!(r#"{{"fixed_route_outcome":"{outcome}"}}"#))?;
                continue;
            }
            Some("request") => {}
            _ => return Err("unexpected timeout-rebind frame".into()),
        }

        let id = json_string_field(&frame, "request_id").ok_or("missing request id")?;
        match json_string_field(&frame, "operation") {
            Some("system.health") => {
                if let Some(delay) = health_delay {
                    thread::sleep(delay);
                }
                write_health_result(output, id)?;
            }
            Some("host.beichen.channels.state") => {
                let revision = json_u64_field(&frame, "state_revision").ok_or("missing state revision")?;
                catalog_revision = match json_string_field(&frame, "status") {
                    Some("ready") => Some(json_u64_field(&frame, "catalog_revision").ok_or("missing catalog revision")?),
                    Some("recovering" | "unavailable") => None,
                    _ => return Err("unexpected channel owner state".into()),
                };
                write_timeout_read_result(output, id, &format!(r#"{{"state_revision":{revision}}}"#))?;
            }
            Some("fixture.waiting") => {
                stalled = Some(id.to_owned());
                write_frame(output, &format!(r#"{{"type":"event","protocol_version":3,"request_id":"{id}","sequence":0,"event":"status","payload":{{"waiting":true}}}}"#))?;
            }
            Some("host.conversation.invoke") if frame.contains(r#""operation":"llm.interactive.model_options""#) => {
                model_read = Some(id.to_owned());
            }
            Some("llm.control.snapshot") if catalog_revision.is_some() => {
                write_timeout_read_result(output, id, r#"{"fixture_default_model":"fixture-model"}"#)?;
            }
            Some("host.conversation.invoke") if catalog_revision.is_some()
                && frame.contains(r#""operation":"conversation.framework.session.sidebar""#) => {
                write_timeout_read_result(output, id, r#"{"fixture_session":"fixture-existing-session"}"#)?;
            }
            Some("fixture.fixed_route_probe") if catalog_revision.is_some() => {
                route_read = Some(id.to_owned());
                write_frame(output, &format!(r#"{{"type":"host_request","protocol_version":3,"parent_request_id":"llm-workbench-browser-service","operation":"llm.workbench.tool_packages.call","gateway_request_id":"fixed-{id}","payload":{{}}}}"#))?;
            }
            _ => return Err("unexpected timeout-rebind operation".into()),
        }
        if let Some(revision) = catalog_revision {
            if let Some(id) = model_read.take() {
                let stalled = stalled.is_some();
                write_timeout_read_result(output, &id, &format!(r#"{{"fixture_catalog_revision":{revision},"fixture_models":["fixture-model"],"stalled_request":{stalled}}}"#))?;
            }
        }
    }
}

fn json_u64_field(frame: &str, field: &str) -> Option<u64> {
    let marker = format!("\"{field}\":");
    let (_, remainder) = frame.split_once(&marker)?;
    let digits = remainder.bytes().take_while(u8::is_ascii_digit).count();
    remainder[..digits].parse().ok()
}

fn write_timeout_read_result(
    output: &mut BufWriter<io::StdoutLock<'_>>,
    id: &str,
    payload: &str,
) -> Result<(), String> {
    write_frame(output, &format!(r#"{{"type":"result","protocol_version":3,"request_id":"{id}","sequence":0,"payload":{payload}}}"#))
}

fn write_health_result(
    output: &mut BufWriter<io::StdoutLock<'_>>,
    request_id: &str,
) -> Result<(), String> {
    write_frame(
        output,
        &format!(
            "{{\"type\":\"result\",\"protocol_version\":3,\"request_id\":\"{request_id}\",\"sequence\":0,\"payload\":{{\"status\":\"ready\",\"protocol\":\"fixture.sidecar.v1\"}}}}"
        ),
    )
}

fn write_frame(output: &mut BufWriter<io::StdoutLock<'_>>, frame: &str) -> Result<(), String> {
    output
        .write_all(frame.as_bytes())
        .and_then(|()| output.write_all(b"\n"))
        .and_then(|()| output.flush())
        .map_err(|error| format!("write frame: {error}"))
}
