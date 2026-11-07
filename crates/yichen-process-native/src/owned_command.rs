use std::{
    io::{Read, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::KillOnCloseJob;

/// Execution and teardown remain separate facts, including on an original failure.
/// Successful teardown confirms an empty job, the original root exit, and finished
/// I/O threads. It is not a barrier for every descendant's process-object signal.
#[derive(Debug)]
pub struct OwnedCommandCompletion {
    pub result: Result<Output, &'static str>,
    pub shutdown: Result<(), &'static str>,
}

/// Runs an already selected native command and owns all of its descendants.
/// The fixed child entry MUST wait for stdin EOF before creating descendants.
/// No input is delivered until the original process handle belongs to the job.
/// This is a lifetime primitive, not a command registry or a scheduler.
pub fn run_stdin_gated_command(
    mut command: Command,
    input: Vec<u8>,
    deadline: Instant,
    max_output_bytes: usize,
) -> Result<OwnedCommandCompletion, &'static str> {
    if input.len() > 1024 * 1024 || !(1..=64 * 1024 * 1024).contains(&max_output_bytes) {
        return Err("process_budget_invalid");
    }
    if Instant::now() >= deadline {
        return Err("process_deadline_expired");
    }
    let mut child = command
        .creation_flags(0x08000000)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "process_launch_failed")?;
    let job = match KillOnCloseJob::assign(&child) {
        Ok(job) => job,
        Err(error) => {
            let _ = child.kill();
            let _ = wait_for_child_exit(&mut child, Instant::now() + Duration::from_secs(5));
            return Err(error);
        }
    };
    let output_budget = Arc::new(AtomicUsize::new(0));
    let output_exceeded = Arc::new(AtomicBool::new(false));
    let stdout = read_output(
        child.stdout.take().ok_or("process_pipe_missing")?,
        Arc::clone(&output_budget),
        Arc::clone(&output_exceeded),
        max_output_bytes,
    );
    let stderr = read_output(
        child.stderr.take().ok_or("process_pipe_missing")?,
        output_budget,
        Arc::clone(&output_exceeded),
        max_output_bytes,
    );
    let mut stdin = child.stdin.take().ok_or("process_pipe_missing")?;
    let writer = thread::spawn(move || stdin.write_all(&input).map_err(|_| "process_input_failed"));
    let result = loop {
        if output_exceeded.load(Ordering::Acquire) {
            break Err("process_output_limit");
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {}
            Err(_) => break Err("process_wait_failed"),
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break Err("process_timeout");
        }
        thread::sleep(remaining.min(Duration::from_millis(10)));
    };
    // Root exit is not tree exit: always close and observe the same owned job,
    // before waiting for pipes that a descendant may still hold open.
    let shutdown_deadline = Instant::now() + Duration::from_secs(5);
    let mut shutdown =
        job.terminate_and_wait(shutdown_deadline.saturating_duration_since(Instant::now()));
    // Job accounting may reach zero before the original process handle signals.
    // Reaping shares the same deadline as job shutdown and the pipe threads.
    shutdown = shutdown.and(wait_for_child_exit(&mut child, shutdown_deadline));
    while (!stdout.is_finished() || !stderr.is_finished() || !writer.is_finished())
        && Instant::now() < shutdown_deadline
    {
        thread::sleep(Duration::from_millis(1));
    }
    let stdout = join_finished(stdout);
    let stderr = join_finished(stderr);
    let written = join_finished(writer);
    if stdout.is_err() || stderr.is_err() || written.is_err() {
        shutdown = shutdown.and(Err("process_io_incomplete"));
    }
    let result = result.and_then(|status| {
        let stdout = stdout??;
        let stderr = stderr??;
        written??;
        if output_exceeded.load(Ordering::Acquire) {
            return Err("process_output_limit");
        }
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    });
    Ok(OwnedCommandCompletion { result, shutdown })
}

fn wait_for_child_exit(child: &mut Child, deadline: Instant) -> Result<(), &'static str> {
    loop {
        if child
            .try_wait()
            .map_err(|_| "process_wait_failed")?
            .is_some()
        {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("process_exit_unconfirmed");
        }
        thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

fn read_output(
    mut stream: impl Read + Send + 'static,
    budget: Arc<AtomicUsize>,
    exceeded: Arc<AtomicBool>,
    limit: usize,
) -> JoinHandle<Result<Vec<u8>, &'static str>> {
    thread::spawn(move || {
        let mut result = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            let read = stream
                .read(&mut buffer)
                .map_err(|_| "process_output_failed")?;
            if read == 0 {
                return Ok(result);
            }
            let before = budget.fetch_add(read, Ordering::AcqRel);
            let accepted = read.min(limit.saturating_sub(before));
            result.extend_from_slice(&buffer[..accepted]);
            if accepted != read {
                exceeded.store(true, Ordering::Release);
                return Err("process_output_limit");
            }
        }
    })
}

fn join_finished<T>(thread: JoinHandle<T>) -> Result<T, &'static str> {
    if !thread.is_finished() {
        return Err("process_io_incomplete");
    }
    thread.join().map_err(|_| "process_io_failed")
}

#[cfg(test)]
#[path = "owned_command_tests.rs"]
mod tests;
