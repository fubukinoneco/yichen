use std::env;
use std::path::Path;
use std::process::{Command, Stdio};

fn main() {
    let python = env::var_os("YICHEN_TEST_PYTHON").expect("owned fixture Python is required");
    let script = Path::new(file!())
        .parent()
        .unwrap()
        .join("beichen_provider_closure_app_worker.py");
    let mut command = Command::new(python);
    command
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
    let status = command
        .status()
        .expect("owned fixture worker did not start");
    std::process::exit(status.code().unwrap_or(1));
}
