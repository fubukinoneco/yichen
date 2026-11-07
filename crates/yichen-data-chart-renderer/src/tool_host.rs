use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use yichen_data_chart_renderer::{Result, plain_path};

const HOST: &str = "core/beichen_hub/data_chart_toolkit/assets/host.mjs";

pub(super) fn main() -> ! {
    // The original Python caller retains its 600-second limit. This process
    // owns the fixed Node chain; even a killed supervisor closes the same job.
    let deadline = Instant::now() + Duration::from_secs(595);
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(600));
        std::process::exit(2);
    });
    let result = execute(deadline);
    let code = match result {
        Ok(output) => {
            let _ = std::io::stdout().write_all(&output.stdout);
            let _ = std::io::stderr().write_all(&output.stderr);
            output.status.code().unwrap_or(1)
        }
        Err(error) => {
            let receipt = serde_json::json!({"code":"runtime/renderer",
                "message":"The owned chart script chain did not complete.",
                "details":{"cause":error}});
            let _ = writeln!(std::io::stderr(), "{receipt}");
            1
        }
    };
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    std::process::exit(code);
}

fn execute(deadline: Instant) -> Result<std::process::Output> {
    let program = PathBuf::from(
        std::env::var_os("CHART_TOOLKIT_PROGRAM_ROOT").ok_or("runtime/program-root")?,
    );
    plain_path(&program, true)?;
    let expected_executable = program.join("runtime/data-chart/yichen-data-chart-renderer.exe");
    let executable = std::env::current_exe().map_err(|_| "runtime/executable")?;
    plain_path(&expected_executable, false)?;
    if executable
        .canonicalize()
        .map_err(|_| "runtime/executable")?
        != expected_executable
            .canonicalize()
            .map_err(|_| "runtime/executable")?
    {
        return Err("runtime/executable");
    }
    let node = program.join("runtime/data-chart/node/node.exe");
    let script = host_script(&program);
    plain_path(&node, false)?;
    plain_path(&script, false)?;
    let mut input = Vec::new();
    std::io::stdin()
        .take(1024 * 1024 + 1)
        .read_to_end(&mut input)
        .map_err(|_| "request/read")?;
    if input.len() > 1024 * 1024 {
        return Err("request/size");
    }
    let mut command = Command::new(node);
    command.arg(script);
    let completion =
        yichen_process_native::run_stdin_gated_command(command, input, deadline, 512 * 1024)?;
    if let Err(error) = completion.shutdown {
        eprintln!("YICHEN-CHART-SHUTDOWN:{error}");
    }
    let output = completion.result?;
    if output.status.success() {
        completion.shutdown?;
    }
    Ok(output)
}

fn host_script(program: &Path) -> PathBuf {
    let packaged = program.join("runtime/beichen-sidecar/_internal");
    if packaged.is_dir() {
        packaged.join(HOST)
    } else {
        program.join(HOST)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_host_has_one_fixed_source_entry_not_a_supplied_command() {
        let program = std::env::temp_dir().join("yichen-chart-absent-program-fixture");
        assert_eq!(host_script(&program), program.join(HOST));
        assert!(!HOST.contains(".."));
        assert_eq!(HOST.rsplit('/').next(), Some("host.mjs"));
    }
}
