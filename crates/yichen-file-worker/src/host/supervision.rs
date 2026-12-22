use super::*;
use std::{
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
};
use yichen_runtime::{ExitCause, ExitObservation, RestartBudget, RestartDecision, StopReason};
use yichen_process_native::KillOnCloseJob;

struct Running {
    child: Child,
    _job: Option<KillOnCloseJob>,
    generation: String,
    launched: Instant,
    last_ping: Instant,
    stopping: bool,
    threads: Vec<std::thread::JoinHandle<()>>,
    bootstrap_diagnostic: Option<&'static str>,
}

pub(super) fn run(core: Arc<Core>, lease: Arc<NativeDomainOwnerLease>, events: mpsc::Receiver<()>) {
    let mut budget = RestartBudget::default();
    let mut next = Some(core.now());
    let mut running: Option<Running> = None;
    let mut draining = Vec::new();
    loop {
        super::thread_ownership::reap_finished(&mut draining);
        if running.is_none() && !core.desired_running.load(Ordering::Acquire) {
            let mut state = core.state.lock().unwrap_or_else(|p| p.into_inner());
            state.process.desired = DesiredProcessState::Stopped;
            state.process.phase = ProcessPhase::Stopped;
            state.process.health = ProcessHealth::NotApplicable;
            state.process.next_restart_at_ms = None;
            state.process.stop_reason = None;
            core.changed.notify_all();
            drop(state);
            if core.shutdown.load(Ordering::Acquire) {
                // No child remains. Do not retain the native lease for an inert
                // pipe thread; unfinished IO keeps its own host thread budget.
                super::thread_ownership::reap_finished(&mut draining);
                return;
            }
            next = None;
        }
        if running.is_none() && core.restart_requested.swap(false, Ordering::AcqRel) {
            schedule(&core, &mut budget, &mut next, None);
        }
        if running.is_none()
            && draining.is_empty()
            && core.desired_running.load(Ordering::Acquire)
            && next.is_some_and(|at| core.now() >= at)
        {
            next = None;
            match spawn(&core, &lease) {
                Ok(value) => running = Some(value),
                Err(_) => schedule(
                    &core,
                    &mut budget,
                    &mut next,
                    Some(ExitObservation {
                        cause: ExitCause::SpawnFailed,
                        exit_code: None,
                        observed_at_ms: core.now(),
                        diagnostic_code: Some("native.file.spawn_failed".into()),
                    }),
                ),
            }
        }
        if let Some(active) = running.as_mut() {
            match active.child.try_wait() {
                Ok(Some(status)) => {
                    let generation = active.generation.clone();
                    let exit = ExitObservation {
                        cause: if status.success() {
                            ExitCause::Clean
                        } else if status.code().is_some() {
                            ExitCause::ExitCode
                        } else {
                            ExitCause::Terminated
                        },
                        exit_code: if status.success() {
                            None
                        } else {
                            status.code()
                        },
                        observed_at_ms: core.now(),
                        diagnostic_code: active.bootstrap_diagnostic.map(str::to_owned),
                    };
                    // Only actual exit removes the connection and releases effects.
                    // Dropping the job also contains any owned descendants.
                    if let Some(mut exited) = running.take() {
                        draining.append(&mut exited.threads);
                        drop(exited);
                    }
                    settled_exit(&core, &generation, exit.clone());
                    if core.desired_running.load(Ordering::Acquire) {
                        schedule(&core, &mut budget, &mut next, Some(exit));
                    }
                    core.restart_requested.store(false, Ordering::Release);
                }
                Ok(None) | Err(_) => {
                    let (lost, ready, heartbeat, connection) = {
                        let mut state = core.state.lock().unwrap_or_else(|p| p.into_inner());
                        if state.generation.as_deref() == Some(&active.generation)
                            && effect_progress::stall_detected(&mut state, Instant::now())
                        {
                            active.bootstrap_diagnostic = Some("native.file.effect_progress_timed_out");
                        }
                        (
                            state.lost,
                            state.ready,
                            state.heartbeat,
                            state.connection.clone(),
                        )
                    };
                    let unhealthy = (!ready
                        && active.launched.elapsed() >= core.config.startup_timeout)
                        || (ready && heartbeat.elapsed() >= Duration::from_secs(5));
                    if lost || unhealthy || !core.desired_running.load(Ordering::Acquire) {
                        if !active.stopping {
                            active.stopping = true;
                            let mut state = core.state.lock().unwrap_or_else(|p| p.into_inner());
                            state.process.desired = DesiredProcessState::Stopped;
                            state.process.phase = ProcessPhase::Stopping;
                            state.process.health = ProcessHealth::NotApplicable;
                            state.process.stop_reason =
                                Some(if core.desired_running.load(Ordering::Acquire) {
                                    StopReason::DependencyUnavailable
                                } else {
                                    StopReason::ApplicationShutdown
                                });
                            state.lost = true;
                            core.changed.notify_all();
                            drop(state);
                            // Not a business-lock/pipe stop. A failed kill never
                            // implies exit; the process and lease stay retained.
                            let _ = active.child.kill();
                        }
                    } else if active.last_ping.elapsed() >= Duration::from_millis(250) {
                        active.last_ping = Instant::now();
                        if let Some(connection) = connection {
                            if connection
                                .controls
                                .try_send(Header::Ping {
                                    generation: active.generation.clone(),
                                })
                                .is_err()
                            {
                                core.lost(&active.generation);
                            }
                            let _ = connection.wake.try_send(());
                        }
                    }
                }
            }
        }
        let _ = events.recv_timeout(Duration::from_millis(50));
    }
}

fn spawn(core: &Arc<Core>, lease: &NativeDomainOwnerLease) -> Result<Running, NativeError> {
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| NativeError::Unavailable)?;
    let generation = random
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let mut child = Command::new(&core.config.executable)
        .arg("--native-worker")
        .current_dir(
            core.config
                .executable
                .parent()
                .ok_or(NativeError::Unavailable)?,
        )
        .creation_flags(0x08000000)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| NativeError::Unavailable)?;
    let (controls_tx, controls_rx) = mpsc::sync_channel(32);
    let (data_tx, data_rx) = mpsc::sync_channel(8);
    let (wake_tx, wake_rx) = mpsc::sync_channel(32);
    let connection = Connection {
        generation: generation.clone(),
        pid: child.id(),
        controls: controls_tx,
        data: data_tx,
        wake: wake_tx,
    };
    {
        let mut state = core.state.lock().unwrap_or_else(|p| p.into_inner());
        state.process.desired = DesiredProcessState::Running;
        state.process.phase = ProcessPhase::Starting;
        state.process.health = ProcessHealth::Pending;
        state.process.operating_system_pid = Some(child.id());
        state.process.next_restart_at_ms = None;
        state.process.stop_reason = None;
        state.generation = Some(generation.clone());
        state.ready = false;
        state.lost = false;
        state.execution = ExecutionStatus::default();
        state.connection = Some(connection.clone());
        core.changed.notify_all();
    }
    let (job, mut bootstrap_diagnostic) = match KillOnCloseJob::assign(&child) {
        Ok(job) => (Some(job), None),
        Err(error) => (None, Some(job_bootstrap_diagnostic(error))),
    };
    let boot = if job.is_some() {
        match lease.duplicate_for_child(&child) {
            Ok(value) => Some(value),
            Err(_) => {
                bootstrap_diagnostic = Some("native.file.owner_lease_duplicate_failed");
                None
            }
        }
    } else {
        None
    };
    let streams = child.stdin.take().zip(child.stdout.take());
    let mut threads = Vec::with_capacity(2);
    if streams.is_none() && bootstrap_diagnostic.is_none() {
        bootstrap_diagnostic = Some("native.file.bootstrap_pipes_unavailable");
    }
    if let (Some(child_lease), Some((stdin, stdout))) = (boot, streams) {
        match pending::start_reader(core.clone(), generation.clone(), stdout) {
            Ok(reader) => {
                threads.push(reader);
                match pending::start_writer(
                    core.clone(),
                    generation.clone(),
                    stdin,
                    controls_rx,
                    data_rx,
                    wake_rx,
                ) {
                    Ok(writer) => {
                        threads.push(writer);
                        if connection
                            .controls
                            .try_send(Header::Bootstrap {
                                version: crate::protocol::VERSION,
                                generation: generation.clone(),
                                source: core.source.clone(),
                                child_lease,
                            })
                            .is_err()
                        {
                            bootstrap_diagnostic = Some("native.file.bootstrap_enqueue_failed");
                            core.lost(&generation);
                        }
                        let _ = connection.wake.try_send(());
                    }
                    Err(_) => {
                        bootstrap_diagnostic = Some("native.file.bootstrap_writer_failed");
                        core.lost(&generation);
                    }
                }
            }
            Err(_) => {
                bootstrap_diagnostic = Some("native.file.bootstrap_reader_failed");
                core.lost(&generation);
            }
        }
    } else {
        core.lost(&generation);
    }
    Ok(Running {
        child,
        _job: job,
        generation,
        launched: Instant::now(),
        last_ping: Instant::now(),
        stopping: false,
        threads,
        bootstrap_diagnostic,
    })
}

fn job_bootstrap_diagnostic(error: &str) -> &'static str {
    match error {
        "job_create_failed" => "native.file.job_create_failed",
        "job_configure_failed" => "native.file.job_configure_failed",
        "job_assign_failed" => "native.file.job_assign_failed",
        _ => "native.file.job_unavailable",
    }
}

#[cfg(test)]
mod tests {
    use super::job_bootstrap_diagnostic;

    #[test]
    fn job_bootstrap_failure_diagnostics_are_finite_and_never_include_external_error_text() {
        for (error, expected) in [
            ("job_create_failed", "native.file.job_create_failed"),
            ("job_configure_failed", "native.file.job_configure_failed"),
            ("job_assign_failed", "native.file.job_assign_failed"),
            ("untrusted/path/or/message", "native.file.job_unavailable"),
        ] {
            assert_eq!(job_bootstrap_diagnostic(error), expected);
        }
    }
}

fn settled_exit(core: &Core, generation: &str, exit: ExitObservation) {
    let pending = {
        let mut state = core.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.generation.as_deref() != Some(generation) {
            return;
        }
        state.connection = None;
        state.release.clear();
        state.ready = false;
        state.lost = true;
        state.process.operating_system_pid = None;
        state.process.phase = ProcessPhase::Stopped;
        state.process.desired = DesiredProcessState::Stopped;
        state.process.health = ProcessHealth::NotApplicable;
        state.process.stop_reason = None;
        state.process.next_restart_at_ms = None;
        state.process.last_exit = Some(exit);
        state.execution = ExecutionStatus::default();
        let pending = std::mem::take(&mut state.pending);
        core.changed.notify_all();
        pending
    };
    for (_, pending) in pending {
        let _ = pending.reply.try_send(Err(if pending.effect && pending.written {
            NativeError::EffectUncertain
        } else {
            NativeError::Unavailable
        }));
    }
}
fn schedule(
    core: &Core,
    budget: &mut RestartBudget,
    next: &mut Option<u64>,
    exit: Option<ExitObservation>,
) {
    let decision = budget.record_failure(core.config.restart_policy, core.now());
    let mut state = core.state.lock().unwrap_or_else(|p| p.into_inner());
    state.process.desired = DesiredProcessState::Running;
    state.process.operating_system_pid = None;
    state.process.health = ProcessHealth::NotApplicable;
    state.process.stop_reason = None;
    if let Some(exit) = exit {
        state.process.last_exit = Some(exit);
    }
    state.process.restart_attempts_in_window = budget.attempts_in_window() as u32;
    match decision {
        RestartDecision::RestartAfter { delay_ms, .. } => {
            let at = core.now().saturating_add(delay_ms);
            *next = Some(at);
            state.process.phase = ProcessPhase::RestartBackoff;
            state.process.next_restart_at_ms = Some(at);
        }
        RestartDecision::Exhausted { .. } => {
            *next = None;
            state.process.phase = ProcessPhase::RestartExhausted;
            state.process.next_restart_at_ms = None;
        }
    }
    core.changed.notify_all();
}
