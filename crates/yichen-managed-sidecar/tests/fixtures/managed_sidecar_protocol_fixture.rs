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
                "--fixture-plan" => {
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
                _ => {}
            }
        }
        Ok(Self {
            data_root: data_root.ok_or_else(|| "data root was not provided".to_owned())?,
            plan: plan.ok_or_else(|| "fixture plan was not provided".to_owned())?,
            delay: delay.unwrap_or_default(),
            ready_exit_after: ready_exit_after.unwrap_or_else(|| Duration::from_millis(500)),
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
