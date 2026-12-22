use super::*;
use crate::overwrite_wire::Step;

const STEP_BUDGET: Duration = Duration::from_secs(120);
const SYNC_BUDGET: Duration = Duration::from_secs(300);
const REPLY_GRACE: Duration = Duration::from_secs(2);

/// Time only bounded native steps, not file workflows that may enumerate or
/// copy an arbitrarily large object. A fresh Pong alone renews no deadline.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Watchdog {
    Queued(Duration),
    Executing(Instant),
    Reconciling(Instant),
}

impl Watchdog {
    pub(super) fn for_command(command: &Command) -> Option<Self> {
        let budget = match command {
            Command::Write { .. } | Command::WriteMoveFileStage { .. } => STEP_BUDGET,
            Command::Sync { .. } => SYNC_BUDGET,
            // NativeOverwrite::step bounds copy/write/verify to one chunk;
            // EOF and starting recovery are single-step operations too.
            Command::OverwriteStep { step, .. } => match step {
                Step::BackupSync | Step::Sync | Step::RestoreSync => SYNC_BUDGET,
                Step::BackupCopy | Step::BackupVerify | Step::Write | Step::Eof | Step::Verify
                | Step::StartRestore | Step::RestoreCopy | Step::RestoreEof | Step::RestoreVerify => {
                    STEP_BUDGET
                }
            },
            #[cfg(feature = "worker-proof")]
            Command::ProofSyncDelay { .. } => Duration::from_millis(600),
            _ => return None,
        };
        Some(Self::Queued(budget))
    }

    fn started(&mut self, now: Instant) {
        if let Self::Queued(budget) = self {
            *self = Self::Executing(now + *budget);
        }
    }

    fn expired(&mut self, now: Instant) -> bool {
        if let Self::Executing(deadline) = self
            && now >= *deadline
        {
            // Keep the same waiter to reconcile a late native reply. Neither
            // a progress deadline nor failure to reply proves no write.
            *self = Self::Reconciling(*deadline + REPLY_GRACE);
        }
        matches!(self, Self::Reconciling(deadline) if now >= *deadline)
    }
}

pub(super) fn observe_activity(state: &mut State, id: Option<u64>, now: Instant) {
    if let Some(pending) = id.and_then(|id| state.pending.get_mut(&id))
        && pending.written
        && let Some(progress) = pending.effect_progress.as_mut()
    {
        progress.started(now);
    }
}

/// The caller holds the generation state lock. Losing the lane closes further
/// admission atomically without releasing any existing effect waiter.
pub(super) fn stall_detected(state: &mut State, now: Instant) -> bool {
    if state.lost || state.process.phase != ProcessPhase::Running {
        return false;
    }
    let stalled = state.pending.values_mut()
        .filter_map(|pending| pending.effect_progress.as_mut())
        .any(|progress| progress.expired(now));
    state.lost |= stalled;
    stalled
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Kind;
    use yichen_file_native::OverwriteStep;

    fn cap(kind: Kind) -> Cap {
        Cap { generation: "a".repeat(64), source: "b".repeat(64),
            root: "c".repeat(64), id: 1, kind }
    }

    fn overwrite_command(step: OverwriteStep) -> Command {
        Command::OverwriteStep { cap: cap(Kind::Overwrite), step: step.into() }
    }

    #[test]
    fn overwrite_watchdog_budgets_bounded_steps_but_not_compound_moves() {
        use OverwriteStep as S;
        for (step, seconds) in [
            (S::BackupCopy, 120), (S::BackupSync, 300), (S::BackupVerify, 120),
            (S::Write, 120), (S::Eof, 120), (S::Sync, 300), (S::Verify, 120),
            (S::StartRestore, 120), (S::RestoreCopy, 120), (S::RestoreEof, 120),
            (S::RestoreSync, 300), (S::RestoreVerify, 120),
        ] {
            let command = overwrite_command(step);
            assert!(command.effect(), "{step:?} must run on the write lane");
            assert_eq!(Watchdog::for_command(&command),
                Some(Watchdog::Queued(Duration::from_secs(seconds))), "{step:?}");
        }
        let compound = Command::ApplyMoveFileMetadata {
            cap: cap(Kind::MoveFileStage), digest: [0; 32],
        };
        assert!(compound.effect());
        assert_eq!(Watchdog::for_command(&compound), None);
    }

    #[test]
    fn overwrite_watchdog_arms_only_the_dispatched_active_request() {
        let command = overwrite_command(OverwriteStep::Write);
        let id = 41;
        let admitted = Instant::now();
        let (reply, waiter) = mpsc::sync_channel(1);
        let mut state = State {
            process: ManagedProcessSnapshot {
                process_id: ManagedProcessId::new("native.local.files").unwrap(),
                desired: DesiredProcessState::Running,
                phase: ProcessPhase::Running,
                health: ProcessHealth::Healthy,
                operating_system_pid: None,
                restart_attempts_in_window: 0,
                next_restart_at_ms: None,
                stop_reason: None,
                last_exit: None,
            },
            generation: Some("a".repeat(64)),
            connection: None,
            pending: BTreeMap::from([(id, Pending {
                effect: command.effect(), written: false, root: command.scope(), view: None,
                effect_progress: Watchdog::for_command(&command), reply,
            })]),
            release: BTreeMap::new(),
            execution: ExecutionStatus::default(),
            lost: false,
            ready: true,
            heartbeat: admitted,
        };
        observe_activity(&mut state, Some(id), admitted);
        state.pending.get_mut(&id).unwrap().written = true;
        observe_activity(&mut state, Some(id + 1), admitted);
        let active = admitted + Duration::from_secs(600);
        assert!(!stall_detected(&mut state, active), "never time an unscheduled step");
        observe_activity(&mut state, Some(id), active);
        let deadline = active + Duration::from_secs(120);
        observe_activity(&mut state, Some(id), deadline);
        assert!(!stall_detected(&mut state, deadline), "allow the original reply grace");
        assert!(stall_detected(&mut state, deadline + REPLY_GRACE));
        assert!(state.lost && state.pending.contains_key(&id));
        assert!(matches!(waiter.try_recv(), Err(mpsc::TryRecvError::Empty)),
            "closing admission does not settle the original effect");
    }

    #[test]
    fn queued_time_and_repeated_activity_do_not_extend_execution_or_grace() {
        let admitted = Instant::now();
        let budget = Duration::from_secs(5);
        let mut progress = Watchdog::Queued(budget);
        let executing = admitted + Duration::from_secs(40);
        assert!(!progress.expired(executing), "no clock before actual execution");
        progress.started(executing);
        progress.started(executing + budget);
        assert_eq!(progress, Watchdog::Executing(executing + budget));
        assert!(!progress.expired(executing + budget));
        let isolate_after = executing + budget + REPLY_GRACE;
        progress.started(isolate_after);
        assert_eq!(progress, Watchdog::Reconciling(isolate_after));
        assert!(progress.expired(isolate_after));
    }
}
