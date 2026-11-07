use std::{
    fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};
use yichen_file_native::ConnectedRoot;
use yichen_process_native::KillOnCloseJob;

pub fn digest() -> String {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).unwrap();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
pub fn executable() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_yichen-file-worker"))
}
pub fn until(timeout: Duration, predicate: impl Fn() -> bool) {
    let start = Instant::now();
    while !predicate() {
        assert!(start.elapsed() < timeout, "bounded condition deadline");
        thread::sleep(Duration::from_millis(20));
    }
}
pub struct Fixture {
    pub root: PathBuf,
}
impl Fixture {
    pub fn new(name: &str) -> Self {
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap();
        let approved = workspace.join(".validation/file-worker-b-20261007");
        fs::create_dir_all(&approved).unwrap();
        let root = approved.join(format!("{name}-{}", digest()));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        assert_eq!(
            root.parent(),
            Some(approved.canonicalize().unwrap().as_path())
        );
        println!(
            "F3 owned native-worker fixture retained: {}",
            root.display()
        );
        Self { root }
    }
    pub fn directory(&self, name: &str) -> ConnectedRoot {
        let path = self.root.join(name);
        fs::create_dir(&path).unwrap();
        ConnectedRoot {
            source: path.as_os_str().to_owned(),
            path,
            label: "Synthetic".into(),
            network: false,
        }
    }
    pub fn write_report(&self, name: &str, value: &serde_json::Value) {
        fs::write(
            self.root.join(name),
            serde_json::to_vec_pretty(value).unwrap(),
        )
        .unwrap();
    }
}
pub fn junction(path: &Path, target: &Path) {
    // Both paths were constructed below this fixture; only create, never delete.
    let result = Command::new("cmd.exe")
        .arg("/D")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(path)
        .arg(target)
        .creation_flags(0x08000000)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "owned synthetic junction: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}
pub struct OwnedChild {
    pub child: Child,
    pub stdin: Option<ChildStdin>,
    pub stdout: ChildStdout,
    _job: KillOnCloseJob,
}
impl OwnedChild {
    pub fn spawn() -> Self {
        let mut child = Command::new(executable())
            .arg("--native-worker")
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let job = KillOnCloseJob::assign(&child).unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        Self {
            child,
            stdin,
            stdout,
            _job: job,
        }
    }
    pub fn wait_exit(&mut self) -> ExitStatus {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "owned child must actually exit"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
