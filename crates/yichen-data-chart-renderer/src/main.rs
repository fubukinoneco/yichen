use std::io::Write;

#[cfg(windows)]
mod tool_host;
#[cfg(windows)]
mod windows;

fn main() {
    #[cfg(windows)]
    if std::env::args().skip(1).eq(["--tool-host"]) {
        tool_host::main();
    }
    // Keep the original 45-second hard limit, leaving five seconds for the
    // supervisor's bounded process-group teardown after the worker returns.
    let worker_deadline = std::time::Instant::now() + std::time::Duration::from_secs(40);
    // Covers stdin stalls and native environment creation as well as page work.
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(45));
        std::process::exit(2);
    });
    let result = execute(worker_deadline);
    let (response, code) = match result {
        Ok(value) => {
            let code = if value["ok"] == true { 0 } else { 1 };
            (value, code)
        }
        Err(error) => (
            serde_json::json!({"schema_version":1,"ok":false,"error":error}),
            1,
        ),
    };
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{response}");
    let _ = stdout.flush();
    std::process::exit(code);
}

fn execute(
    worker_deadline: std::time::Instant,
) -> yichen_data_chart_renderer::Result<serde_json::Value> {
    let request = yichen_data_chart_renderer::read_request(std::io::stdin().lock())?;
    request.validate_paths()?;
    #[cfg(windows)]
    {
        let args = std::env::args().skip(1).collect::<Vec<_>>();
        if args == ["--worker"] {
            windows::render(request, worker_deadline)
        } else if args.is_empty() {
            supervise(request, worker_deadline)
        } else {
            Err("request/arguments")
        }
    }
    #[cfg(not(windows))]
    {
        Err("runtime/platform")
    }
}

#[cfg(windows)]
fn supervise(
    request: yichen_data_chart_renderer::Request,
    deadline: std::time::Instant,
) -> yichen_data_chart_renderer::Result<serde_json::Value> {
    use std::process::Command;
    let exe = std::env::current_exe().map_err(|_| "runtime/executable")?;
    let mut command = Command::new(exe);
    command.arg("--worker").current_dir(&request.workspace_root);
    let input = serde_json::to_vec(&request).map_err(|_| "runtime/worker")?;
    let completion =
        yichen_process_native::run_stdin_gated_command(command, input, deadline, 65536)?;
    let result = completion.result.and_then(|output| {
        if cfg!(feature = "exit-diagnostics") {
            let _ = std::io::stderr().write_all(&output.stderr);
        }
        let value: serde_json::Value =
            serde_json::from_slice(&output.stdout).map_err(|_| "runtime/worker-output")?;
        if (output.status.success() && value["ok"] == true)
            || (!output.status.success() && value["ok"] == false && value["error"].is_string())
        {
            Ok(value)
        } else {
            Err("render/worker-failed")
        }
    });
    if let Err(error) = completion.shutdown {
        eprintln!("YICHEN-CHART-SHUTDOWN:{error}");
    }
    complete_supervision(result, completion.shutdown)
}

#[cfg(windows)]
fn complete_supervision(
    result: yichen_data_chart_renderer::Result<serde_json::Value>,
    shutdown: yichen_data_chart_renderer::Result<()>,
) -> yichen_data_chart_renderer::Result<serde_json::Value> {
    let value = result?;
    if value["ok"] == true {
        shutdown?;
    }
    Ok(value)
}

#[cfg(all(test, windows))]
mod tests {
    use super::complete_supervision;
    use serde_json::json;

    #[test]
    fn job_supervision_success_requires_confirmed_exit() {
        assert_eq!(
            complete_supervision(Ok(json!({"ok":true})), Err("job_exit_timeout")),
            Err("job_exit_timeout")
        );
        assert_eq!(
            complete_supervision(Ok(json!({"ok":true})), Ok(())),
            Ok(json!({"ok":true}))
        );
    }

    #[test]
    fn job_supervision_preserves_original_chart_error() {
        assert_eq!(
            complete_supervision(Err("render/geometry"), Err("job_status_failed")),
            Err("render/geometry")
        );
        let failed = json!({"ok":false,"error":"render/geometry"});
        assert_eq!(
            complete_supervision(Ok(failed.clone()), Err("job_exit_timeout")),
            Ok(failed)
        );
    }
}
