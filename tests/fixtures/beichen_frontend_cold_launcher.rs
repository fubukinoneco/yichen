use std::env;
use std::path::Path;
use std::process::{Command, Stdio};

fn main() {
    let python = env::var_os("YICHEN_TEST_PYTHON").unwrap_or_else(|| "python".into());
    let script = Path::new(file!()).with_file_name("beichen_frontend_cold_worker.py");
    let mut command = Command::new(python);
    command
        .args(["-I", "-S", "-B"])
        .arg(script)
        .args(env::args_os().skip(1))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let status = command.status().expect("synthetic sidecar did not start");
    std::process::exit(status.code().unwrap_or(1));
}
