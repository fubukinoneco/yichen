use super::KillOnCloseJob;
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

const FIXTURE: &str = "windows_job::tests::job_fixture";
const READY: &str = "YICHEN-JOB-FIXTURE-READY";

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_fixture(role: &str) -> OwnedChild {
    OwnedChild(
        Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", FIXTURE, "--ignored", "--nocapture"])
            .env("YICHEN_JOB_FIXTURE_ROLE", role)
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn owned test process"),
    )
}

fn wait_for_ready(child: &mut Child) -> std::thread::JoinHandle<()> {
    let stdout = child.stdout.take().expect("fixture output");
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line.contains(READY) {
                let _ = tx.send(());
            }
        }
    });
    rx.recv_timeout(Duration::from_secs(5))
        .expect("fixture readiness");
    thread
}

#[test]
#[ignore = "private child entry, invoked by the parent job test"]
fn job_fixture() {
    let role = std::env::var("YICHEN_JOB_FIXTURE_ROLE").expect("private fixture role");
    // A failed parent test cannot leave an indefinitely waiting fixture.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(15));
        std::process::exit(90);
    });
    let mut input = std::io::stdin().lock();
    let mut token = [0];
    if role == "tree" {
        input.read_exact(&mut token).expect("assignment gate");
        let mut descendant = spawn_fixture("leaf");
        let _descendant_output = wait_for_ready(&mut descendant.0);
        println!("{READY}");
        std::io::stdout().flush().expect("fixture ready flush");
        let _ = input.read_exact(&mut token);
    } else {
        assert_eq!(role, "leaf");
        println!("{READY}");
        std::io::stdout().flush().expect("fixture ready flush");
        let _ = input.read_exact(&mut token);
    }
}

#[test]
fn job_shutdown_waits_for_descendants_and_leaves_unassigned_process_running() {
    let mut unrelated = spawn_fixture("leaf");
    let unrelated_output = wait_for_ready(&mut unrelated.0);
    let mut owned = spawn_fixture("tree");
    let job = KillOnCloseJob::assign(&owned.0).expect("owned job");
    owned
        .0
        .stdin
        .as_mut()
        .expect("assignment pipe")
        .write_all(&[1])
        .expect("allow descendant");
    let owned_output = wait_for_ready(&mut owned.0);
    assert_eq!(
        job.wait_until_empty(Duration::ZERO),
        Err("job_exit_timeout")
    );
    job.terminate_and_wait(Duration::from_secs(5))
        .expect("entire job exited");
    assert!(!owned.0.wait().expect("owned exit").success());
    owned_output.join().expect("owned output ended");
    assert!(unrelated.0.try_wait().expect("unassigned status").is_none());
    unrelated.0.stdin.take();
    assert!(
        unrelated
            .0
            .wait()
            .expect("unassigned normal exit")
            .success()
    );
    unrelated_output.join().expect("unassigned output ended");
}

#[test]
fn job_shutdown_rejects_invalid_handle_instead_of_claiming_exit() {
    // NULL means "the current job" for QueryInformationJobObject, not an
    // invalid job. INVALID_HANDLE_VALUE cannot identify an owned job.
    let job = KillOnCloseJob { handle: -1 };
    assert_eq!(
        job.wait_until_empty(Duration::ZERO),
        Err("job_status_failed")
    );
    assert_eq!(
        job.terminate_and_wait(Duration::ZERO),
        Err("job_terminate_failed")
    );
}
