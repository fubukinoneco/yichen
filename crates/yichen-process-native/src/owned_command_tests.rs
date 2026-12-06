use super::{OwnedCommandCompletion, run_stdin_gated_command};
use crate::KillOnCloseJob;
use std::{
    fs,
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
};

const FIXTURE: &str = "owned_command::tests::owned_command_fixture";
const ROLE: &str = "YICHEN_OWNED_COMMAND_FIXTURE_ROLE";
const DIRECTORY: &str = "YICHEN_OWNED_COMMAND_FIXTURE_DIRECTORY";
const WATCHDOG_SECONDS: u64 = 20;
static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

struct FixtureDirectory(PathBuf);

impl FixtureDirectory {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("fixture clock")
            .as_nanos();
        let sequence = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "yichen-owned-command-{}-{nonce}-{sequence}",
            std::process::id(),
        ));
        fs::create_dir(&directory).expect("exclusive fixture directory");
        Self(directory)
    }
}

impl Drop for FixtureDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct ProcessObservation(HANDLE);

impl ProcessObservation {
    fn open_fixture(process_id: u32) -> Self {
        // SAFETY: this PID was just published by our EOF-gated fixture, which
        // remains alive behind its release gate. Only synchronization is granted.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, process_id) }
            .expect("open the still-live owned fixture");
        let observation = Self(handle);
        observation.assert_running();
        observation
    }

    fn assert_running(&self) {
        // SAFETY: this observation exclusively owns a live process handle.
        assert_eq!(unsafe { WaitForSingleObject(self.0, 0) }, WAIT_TIMEOUT);
    }

    fn assert_exited(&self, timeout: Duration) {
        let milliseconds = u32::try_from(timeout.as_millis()).expect("bounded process wait");
        // SAFETY: the same handle was acquired before releasing or killing the
        // fixture. No lookup by PID after termination can observe a reused PID.
        assert_eq!(
            unsafe { WaitForSingleObject(self.0, milliseconds) },
            WAIT_OBJECT_0,
        );
    }

    fn assert_exited_before(&self, deadline: Instant) {
        self.assert_exited(deadline.saturating_duration_since(Instant::now()));
    }
}

impl Drop for ProcessObservation {
    fn drop(&mut self) {
        // SAFETY: this is the handle exclusively acquired by open_fixture.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct RunningCommand {
    result: mpsc::Receiver<Result<OwnedCommandCompletion, &'static str>>,
    thread: JoinHandle<()>,
    deadline: Instant,
}

impl RunningCommand {
    fn start(directory: &Path, role: &str, timeout: Duration) -> Self {
        let command = fixture_command(directory, role);
        let (sender, result) = mpsc::channel();
        let deadline = Instant::now() + timeout;
        let thread = thread::spawn(move || {
            let completion =
                run_stdin_gated_command(command, b"owned input".to_vec(), deadline, 16 * 1024);
            let _ = sender.send(completion);
        });
        Self {
            result,
            thread,
            deadline,
        }
    }

    fn finish(self, timeout: Duration) -> OwnedCommandCompletion {
        let completion = self
            .result
            .recv_timeout(timeout)
            .expect("owned execution and pipes finished within the bounded wait")
            .expect("fixture command started");
        self.thread
            .join()
            .expect("owned command supervisor returned");
        completion
    }
}

fn fixture_command(directory: &Path, role: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().expect("test executable"));
    command
        .args(["--exact", FIXTURE, "--ignored", "--nocapture"])
        .env(ROLE, role)
        .env(DIRECTORY, directory)
        .creation_flags(0x08000000);
    command
}

fn publish_processes(directory: &Path, file: &str, processes: &[u32]) {
    let bytes = serde_json::to_vec(processes).expect("fixture process record");
    fs::write(directory.join(file), bytes).expect("publish fixture process record");
}

fn wait_for_processes(directory: &Path, file: &str, count: usize) -> Vec<u32> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(bytes) = fs::read(directory.join(file)) {
            if let Ok(processes) = serde_json::from_slice::<Vec<u32>>(&bytes) {
                if processes.len() == count && processes.iter().all(|process| *process != 0) {
                    return processes;
                }
            }
        }
        assert!(Instant::now() < deadline, "fixture readiness: {file}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_release(directory: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !directory.join("release").exists() {
        assert!(Instant::now() < deadline, "fixture release gate");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "private EOF-gated child entry, invoked only by owned-command tests"]
fn owned_command_fixture() {
    let role = std::env::var(ROLE).expect("private fixture role");
    let directory = PathBuf::from(std::env::var_os(DIRECTORY).expect("private fixture directory"));
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(WATCHDOG_SECONDS));
        std::process::exit(90);
    });
    if role == "independent" {
        publish_processes(&directory, "independent.json", &[std::process::id()]);
    }
    // All entries that can create descendants first consume the complete EOF gate.
    let mut input = Vec::new();
    std::io::stdin()
        .read_to_end(&mut input)
        .expect("complete stdin gate");
    match role.as_str() {
        "echo" => {
            assert_eq!(input, b"owned input");
            std::io::stdout()
                .write_all(b"OWNED-STDOUT:owned input\n")
                .expect("fixture stdout");
            std::io::stderr()
                .write_all(b"OWNED-STDERR:complete\n")
                .expect("fixture stderr");
            std::io::stdout().flush().expect("fixture stdout flush");
            std::io::stderr().flush().expect("fixture stderr flush");
        }
        "budget" => {
            std::io::stdout()
                .write_all(&[b'o'; 4096])
                .expect("budget stdout");
            std::io::stdout().flush().expect("budget stdout flush");
            std::io::stderr()
                .write_all(&[b'e'; 4096])
                .expect("budget stderr");
            std::io::stderr().flush().expect("budget stderr flush");
        }
        "leaf" => {
            publish_processes(&directory, "leaf.json", &[std::process::id()]);
            thread::sleep(Duration::from_secs(WATCHDOG_SECONDS));
        }
        "root-exit" | "root-error" | "hold-tree" => {
            let descendant = fixture_command(&directory, "leaf")
                .stdin(Stdio::null())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn()
                .expect("spawn owned pipe-holding descendant");
            assert_eq!(
                wait_for_processes(&directory, "leaf.json", 1),
                [descendant.id()],
            );
            publish_processes(
                &directory,
                "tree.json",
                &[std::process::id(), descendant.id()],
            );
            // Dropping Child does not terminate it: this deliberately leaves a
            // descendant holding both inherited output pipes after root exit.
            drop(descendant);
            if role == "hold-tree" {
                thread::sleep(Duration::from_secs(WATCHDOG_SECONDS));
            } else {
                wait_for_release(&directory);
                std::process::exit(if role == "root-error" { 17 } else { 0 });
            }
        }
        "supervisor" => {
            let completion = run_stdin_gated_command(
                fixture_command(&directory, "hold-tree"),
                b"owned input".to_vec(),
                Instant::now() + Duration::from_secs(15),
                16 * 1024,
            )
            .expect("supervised command started");
            assert!(completion.result.is_ok(), "supervisor must be killed first");
        }
        "independent" => {}
        _ => panic!("unknown private fixture role"),
    }
    std::process::exit(0);
}

#[test]
fn owned_command_collects_stdout_stderr_and_complete_stdin() {
    let directory = FixtureDirectory::new();
    let completion = run_stdin_gated_command(
        fixture_command(&directory.0, "echo"),
        b"owned input".to_vec(),
        Instant::now() + Duration::from_secs(5),
        4096,
    )
    .expect("fixture command started");
    assert_eq!(completion.shutdown, Ok(()));
    let output = completion.result.expect("successful owned command");
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("OWNED-STDOUT:owned input\n"));
    assert_eq!(output.stderr, b"OWNED-STDERR:complete\n");
}

fn assert_root_exit_stops_pipe_holding_descendant(role: &str, exit_code: i32) {
    let directory = FixtureDirectory::new();
    let running = RunningCommand::start(&directory.0, role, Duration::from_secs(12));
    let processes = wait_for_processes(&directory.0, "tree.json", 2);
    let root = ProcessObservation::open_fixture(processes[0]);
    let descendant = ProcessObservation::open_fixture(processes[1]);
    let shutdown_deadline = Instant::now() + Duration::from_secs(5);
    fs::write(directory.0.join("release"), b"release").expect("release owned root");
    let completion = running.finish(Duration::from_secs(7));
    assert_eq!(completion.shutdown, Ok(()));
    assert_eq!(
        completion
            .result
            .expect("observed root output")
            .status
            .code(),
        Some(exit_code),
    );
    root.assert_exited(Duration::ZERO);
    descendant.assert_exited_before(shutdown_deadline);
}

#[test]
fn root_success_does_not_leave_descendants_holding_output_pipes() {
    assert_root_exit_stops_pipe_holding_descendant("root-exit", 0);
}

#[test]
fn root_failure_preserves_exit_status_and_stops_descendants() {
    assert_root_exit_stops_pipe_holding_descendant("root-error", 17);
}

#[test]
fn command_timeout_stops_the_original_owned_tree() {
    let directory = FixtureDirectory::new();
    let running = RunningCommand::start(&directory.0, "hold-tree", Duration::from_secs(8));
    let processes = wait_for_processes(&directory.0, "tree.json", 2);
    let root = ProcessObservation::open_fixture(processes[0]);
    let descendant = ProcessObservation::open_fixture(processes[1]);
    let shutdown_deadline = running.deadline + Duration::from_secs(5);
    let completion = running.finish(Duration::from_secs(14));
    assert_eq!(completion.shutdown, Ok(()));
    assert_eq!(completion.result.err(), Some("process_timeout"));
    root.assert_exited(Duration::ZERO);
    descendant.assert_exited_before(shutdown_deadline);
}

#[test]
fn command_output_budget_is_shared_between_stdout_and_stderr() {
    let directory = FixtureDirectory::new();
    let completion = run_stdin_gated_command(
        fixture_command(&directory.0, "budget"),
        Vec::new(),
        Instant::now() + Duration::from_secs(5),
        6144,
    )
    .expect("fixture command started");
    assert_eq!(completion.shutdown, Ok(()));
    assert_eq!(completion.result.err(), Some("process_output_limit"));
}

#[test]
fn killing_only_the_supervisor_stops_its_tree_but_not_an_independent_process() {
    let unrelated_directory = FixtureDirectory::new();
    let mut unrelated = OwnedChild(
        fixture_command(&unrelated_directory.0, "independent")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn independent owned fixture"),
    );
    assert_eq!(
        wait_for_processes(&unrelated_directory.0, "independent.json", 1),
        [unrelated.0.id()],
    );
    let directory = FixtureDirectory::new();
    let mut supervisor = OwnedChild(
        fixture_command(&directory.0, "supervisor")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn owned supervisor"),
    );
    // This parent-owned fallback remains open throughout every assertion; it
    // cannot explain tree exit when only the supervisor process is killed.
    let fallback = KillOnCloseJob::assign(&supervisor.0).expect("fixture fallback job");
    drop(supervisor.0.stdin.take());
    let processes = wait_for_processes(&directory.0, "tree.json", 2);
    let root = ProcessObservation::open_fixture(processes[0]);
    let descendant = ProcessObservation::open_fixture(processes[1]);
    assert!(
        supervisor
            .0
            .try_wait()
            .expect("supervisor status")
            .is_none()
    );
    let shutdown_deadline = Instant::now() + Duration::from_secs(5);
    supervisor
        .0
        .kill()
        .expect("kill only our supervisor handle");
    assert!(!supervisor.0.wait().expect("supervisor exit").success());
    root.assert_exited_before(shutdown_deadline);
    descendant.assert_exited_before(shutdown_deadline);
    assert!(
        unrelated
            .0
            .try_wait()
            .expect("independent status")
            .is_none()
    );
    drop(unrelated.0.stdin.take());
    assert!(
        unrelated
            .0
            .wait()
            .expect("independent normal exit")
            .success()
    );
    fallback
        .terminate_and_wait(Duration::from_secs(5))
        .expect("empty fallback job");
}

#[test]
fn invalid_budgets_expired_deadlines_and_launch_failures_are_not_started() {
    let directory = FixtureDirectory::new();
    let absent_program = directory.0.join("absent-fixture.exe");
    for (input, budget) in [
        (Vec::new(), 0),
        (Vec::new(), 64 * 1024 * 1024 + 1),
        (vec![0; 1024 * 1024 + 1], 4096),
    ] {
        let result = run_stdin_gated_command(
            Command::new(&absent_program),
            input,
            Instant::now() + Duration::from_secs(5),
            budget,
        );
        assert!(matches!(result, Err("process_budget_invalid")));
    }
    let expired = run_stdin_gated_command(
        Command::new(&absent_program),
        Vec::new(),
        Instant::now(),
        4096,
    );
    assert!(matches!(expired, Err("process_deadline_expired")));
    let missing = run_stdin_gated_command(
        Command::new(&absent_program),
        Vec::new(),
        Instant::now() + Duration::from_secs(5),
        4096,
    );
    assert!(matches!(missing, Err("process_launch_failed")));
}
