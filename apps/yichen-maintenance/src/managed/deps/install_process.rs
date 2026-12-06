//! Install-only budget and completion policy for owned Windows subprocesses.
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use yichen_process_native::{JobChild, JobLaunchError};

const POLL: Duration = Duration::from_millis(25);
const STOP_GRACE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Failure {
    Launch,
    Observation,
    Deadline,
    ShutdownUnconfirmed,
}

pub(super) fn run(command: &Command, deadline: Instant) -> Result<u32, Failure> {
    let child = launch(command, deadline)?;
    supervise(&child, deadline)
}

fn launch(command: &Command, deadline: Instant) -> Result<JobChild, Failure> {
    // This private caller builds fixed commands with inherited environment plus
    // explicit overrides. No Command stdio or env-clear settings are projected.
    let args = command.get_args().collect::<Vec<_>>();
    let env = command.get_envs().collect::<Vec<_>>();
    JobChild::launch(
        Path::new(command.get_program()),
        &args,
        command.get_current_dir(),
        &env,
        deadline,
    )
    .map_err(|error| match error {
        JobLaunchError::Launch => Failure::Launch,
        JobLaunchError::Deadline => Failure::Deadline,
    })
}

fn supervise(child: &JobChild, deadline: Instant) -> Result<u32, Failure> {
    match wait(child, deadline) {
        Ok(exit) => Ok(exit),
        Err(error) => {
            // A termination request (or Job drop) is not proof of shutdown.
            let _ = child.terminate();
            wait(child, Instant::now() + STOP_GRACE).map_err(|_| Failure::ShutdownUnconfirmed)?;
            Err(error)
        }
    }
}

fn wait(child: &JobChild, deadline: Instant) -> Result<u32, Failure> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Failure::Deadline);
        }
        if let Some(exit) = child.try_wait().map_err(|_| Failure::Observation)? {
            return Ok(exit);
        }
        std::thread::sleep(POLL.min(remaining));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::deps::{
        FamilyState, INSTALL_TIMEOUT, Lease, SOVITS_FAMILY, clean_python, create_install_stage,
        execute, tests::Fixture, write_family_state,
    };
    use std::fs::{self, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;

    const ROLE: &str = "YICHEN_TEST_INSTALL_STAGE_ROLE";
    const WORK: &str = "YICHEN_TEST_INSTALL_STAGE_WORK";
    const FIXTURE: &str = "managed::deps::install_process::tests::child_fixture";
    const ARGV: &str = r#"path with spaces \"quoted\" suffix\"#;

    fn command(work: &Path, role: &str) -> Command {
        let mut command = clean_python(&std::env::current_exe().unwrap());
        command
            .args(["--exact", FIXTURE, "--nocapture", "--skip", ARGV])
            .env(ROLE, role)
            .env(WORK, work)
            .current_dir(work);
        command
    }

    #[test]
    fn child_fixture() {
        let Ok(role) = std::env::var(ROLE) else {
            return;
        };
        let work: PathBuf = std::env::var_os(WORK).unwrap().into();
        assert!(
            work.canonicalize()
                .unwrap()
                .starts_with(std::env::temp_dir().canonicalize().unwrap())
        );
        if role == "root" {
            fs::write(work.join("root-started"), b"root entered the test fixture").unwrap();
        }
        assert_eq!(
            std::env::current_dir().unwrap().canonicalize().unwrap(),
            work.canonicalize().unwrap()
        );
        assert!(std::env::args_os().any(|argument| argument == ARGV));
        assert_eq!(std::env::var("PIP_CONFIG_FILE").unwrap(), "nul");
        match role.as_str() {
            "root" => {
                let mut child = command(&work, "descendant")
                    .creation_flags(0x0800_0000)
                    .spawn()
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(12);
                while !work.join("holding").exists() {
                    assert!(Instant::now() < deadline && child.try_wait().unwrap().is_none());
                    std::thread::sleep(POLL);
                }
                fs::write(work.join("root-exiting"), b"root returns before descendant").unwrap();
                std::process::exit(0);
            }
            "descendant" => {
                let _lock = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .share_mode(0)
                    .open(work.join("locked"))
                    .unwrap();
                fs::write(work.join("holding"), b"descendant holds exclusive lock").unwrap();
                std::thread::sleep(Duration::from_secs(30));
            }
            "retry" => fs::write(work.join("finished"), b"fresh attempt").unwrap(),
            _ => panic!("invalid fixture role"),
        }
    }

    #[test]
    fn deadline_ends_a_descendant_after_root_exit_before_fresh_retry() {
        let fixture = Fixture::new();
        let context = &fixture.context;
        let held = Lease::acquire(context, "dependencies.lock").unwrap();
        write_family_state(
            context,
            SOVITS_FAMILY,
            &FamilyState {
                schema_version: 1,
                active: Some(fixture.environment("g-active")),
                pending: Some(fixture.environment("g-pending")),
            },
        )
        .unwrap();
        let record = context.state_root.join("deps/shared-gpu.json");
        let before = fs::read(&record).unwrap();
        let (environment, work) = create_install_stage(context, "stage-before-timeout").unwrap();
        // Qualify the workload before injecting a timeout; binary startup time
        // and Windows scanning must not stand in for a hung descendant.
        let ready_by = Instant::now() + Duration::from_secs(20);
        let child = launch(&command(&work, "root"), ready_by).unwrap();
        while !work.join("root-exiting").is_file() {
            assert_eq!(
                child.try_wait().unwrap(),
                None,
                "fixture exited before readiness"
            );
            assert!(
                Instant::now() < ready_by,
                "fixture not ready: root_started={}, descendant_holding={}",
                work.join("root-started").exists(),
                work.join("holding").exists()
            );
            std::thread::sleep(POLL);
        }
        assert!(work.join("holding").is_file());
        assert_eq!(
            child.try_wait().unwrap(),
            None,
            "root exit is not tree exit"
        );
        let started = Instant::now();
        assert_eq!(
            supervise(&child, started + Duration::from_millis(500)),
            Err(Failure::Deadline)
        );
        assert!(started.elapsed() < Duration::from_secs(7));
        assert!(child.try_wait().unwrap().is_some());
        assert_eq!(
            Lease::acquire(context, "dependencies.lock").err().unwrap(),
            "maintenance.managed.operation_busy"
        );
        // The descendant held this file without sharing; reacquiring it proves
        // the real timed-out descendant has released its OS resources.
        drop(
            OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(work.join("locked"))
                .unwrap(),
        );
        assert_eq!(fs::read(&record).unwrap(), before);
        drop(held);

        let _retry = Lease::acquire(context, "dependencies.lock").unwrap();
        assert_eq!(
            create_install_stage(context, "stage-before-timeout").unwrap_err(),
            "maintenance.dependencies.install_stage_unavailable"
        );
        let (_, fresh) = create_install_stage(context, "fresh-attempt").unwrap();
        assert_eq!(
            execute(&command(&fresh, "retry"), Instant::now()).unwrap_err(),
            INSTALL_TIMEOUT
        );
        assert!(!fresh.join("finished").exists());
        execute(
            &command(&fresh, "retry"),
            Instant::now() + Duration::from_secs(15),
        )
        .unwrap();
        assert_eq!(fs::read(fresh.join("finished")).unwrap(), b"fresh attempt");
        assert_eq!(fs::read(&record).unwrap(), before);
        assert!(work.join("locked").is_file());
        assert!(!environment.join("ready.json").exists());
    }
}
