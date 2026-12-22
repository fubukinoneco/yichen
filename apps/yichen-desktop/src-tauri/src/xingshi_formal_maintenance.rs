use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lane {
    History,
    Organizer,
    Recovery,
}

impl Lane {
    pub(super) fn stage(self) -> &'static str {
        match self {
            Self::History => "history_maintenance",
            Self::Organizer => "due_organizer",
            Self::Recovery => "backup_recovery",
        }
    }

    // Only failures local to this operation may yield. In particular, an
    // uncertain claim/dispatch or an integrity/scope failure is not a yield.
    fn can_defer(self, code: &str) -> bool {
        match self {
            Self::History => code == "xingshi.formal_history_maintenance_failed",
            Self::Organizer => matches!(
                code,
                "xingshi.organizer_receipt_reconcile_failed"
                    | "xingshi.organizer_memory_origin_unavailable"
                    | "xingshi.organizer_plan_cursor_failed"
                    | "xingshi.organizer_plan_persist_failed"
                    | "xingshi.organizer_maintenance_cursor_failed"
                    | "xingshi.organizer_maintenance_plan_persist_failed"
                    | "xingshi.organizer_admission_failed"
            ),
            Self::Recovery => code == "xingshi.recovery.repair_schedule_failed",
        }
    }
}

#[derive(Clone, Copy)]
struct Retry {
    code: &'static str,
    delay: Duration,
    after: Instant,
}

/// Owned by one supervisor thread. Never sleep under the online operation
/// guard, and never reuse a backoff for a different owner or settings revision.
#[derive(Default)]
pub(super) struct MaintenanceCadence {
    epoch: String,
    workspace: String,
    settings_revision: u64,
    retries: [Option<Retry>; 3],
}

impl MaintenanceCadence {
    pub(super) fn run(
        &mut self,
        epoch: &str,
        workspace: &str,
        settings_revision: u64,
        now: Instant,
        mut execute: impl FnMut(Lane) -> Result<(), &'static str>,
    ) -> Result<Option<&'static str>, &'static str> {
        if self.epoch != epoch
            || self.workspace != workspace
            || self.settings_revision != settings_revision
        {
            self.epoch = epoch.to_owned();
            self.workspace = workspace.to_owned();
            self.settings_revision = settings_revision;
            self.retries = [None; 3];
        }
        let mut degraded = None;
        for (lane, retry) in [Lane::History, Lane::Organizer, Lane::Recovery]
            .into_iter()
            .zip(&mut self.retries)
        {
            if let Some(previous) = retry.filter(|prior| prior.after > now) {
                degraded.get_or_insert(previous.code);
                continue;
            }
            match execute(lane) {
                Ok(()) => *retry = None,
                Err(code) if lane.can_defer(code) => {
                    let delay = retry.map_or(Duration::from_secs(30), |prior| {
                        (prior.delay * 2).min(Duration::from_secs(300))
                    });
                    *retry = Some(Retry {
                        code,
                        delay,
                        after: now + delay,
                    });
                    degraded.get_or_insert(code);
                }
                Err(code) => return Err(code),
            }
        }
        Ok(degraded)
    }
}

pub(super) struct HistorySweep {
    pub(super) workspace: String,
    pub(super) date: String,
    pub(super) as_of_ms: u64,
    pub(super) next_page: Option<Instant>,
}

impl HistorySweep {
    pub(super) fn due(
        previous: Option<&Self>,
        workspace: &str,
        date: &str,
        now_ms: u64,
        now: Instant,
    ) -> Option<u64> {
        let Some(prior) = previous.filter(|p| p.workspace == workspace && p.date == date) else {
            return Some(now_ms);
        };
        prior
            .next_page
            .filter(|resume| *resume <= now)
            .map(|_| prior.as_of_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contention_backs_off_only_the_failed_lane_and_resets_after_success() {
        let now = Instant::now();
        let mut cadence = MaintenanceCadence::default();
        let mut attempts = [0_usize; 3];
        for tick in [0, 15, 30, 60, 90, 91] {
            let alert = cadence.run(
                "owner",
                "workspace",
                1,
                now + Duration::from_secs(tick),
                |lane| {
                    attempts[lane as usize] += 1;
                    match lane {
                        Lane::History if tick < 90 => {
                            Err("xingshi.formal_history_maintenance_failed")
                        }
                        Lane::Organizer if tick == 15 => {
                            Err("xingshi.organizer_plan_cursor_failed")
                        }
                        _ => Ok(()),
                    }
                },
            );
            assert_eq!(alert.unwrap().is_some(), tick < 90);
        }
        assert_eq!(attempts, [4, 5, 6]);
    }

    #[test]
    fn scope_change_restarts_backoff_and_stop_or_unknown_effect_aborts_the_pass() {
        let now = Instant::now();
        let mut cadence = MaintenanceCadence::default();
        let mut history = 0;
        for (epoch, workspace, revision) in [
            ("a", "x", 1),
            ("a", "x", 1),
            ("b", "x", 1),
            ("b", "x", 2),
            ("b", "y", 2),
        ] {
            let alert = cadence.run(epoch, workspace, revision, now, |lane| {
                if lane == Lane::History {
                    history += 1;
                    return Err("xingshi.formal_history_maintenance_failed");
                }
                Ok(())
            });
            assert_eq!(alert, Ok(Some("xingshi.formal_history_maintenance_failed")));
        }
        assert_eq!(history, 4);
        for code in [
            "xingshi.formal_supervisor_stopped",
            "xingshi.formal_quarantined",
            "xingshi.organizer_claim_failed",
            "identity.session_changed",
        ] {
            let result = cadence.run("b", "y", 2, now, |lane| {
                assert_eq!(lane, Lane::Organizer);
                Err(code)
            });
            assert_eq!(result, Err(code));
        }
    }

    #[test]
    fn history_pages_keep_one_cutoff_and_do_not_reopen_a_finished_day() {
        let now = Instant::now();
        let mut sweep = HistorySweep {
            workspace: "x".to_owned(),
            date: "day".to_owned(),
            as_of_ms: 123,
            next_page: Some(now),
        };
        assert_eq!(
            HistorySweep::due(Some(&sweep), "x", "day", 456, now),
            Some(123)
        );
        sweep.next_page = None;
        assert_eq!(HistorySweep::due(Some(&sweep), "x", "day", 456, now), None);
        assert_eq!(
            HistorySweep::due(Some(&sweep), "y", "day", 456, now),
            Some(456)
        );
        assert_eq!(
            HistorySweep::due(Some(&sweep), "x", "tomorrow", 456, now),
            Some(456)
        );
    }
}
