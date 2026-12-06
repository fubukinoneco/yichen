use serde::Serialize;
use std::{collections::BTreeMap, sync::Mutex};
use yichen_runtime::ProcessPhase;

pub(crate) const CHANGED_EVENT: &str = "desktop:startup-progress-changed";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stage {
    Postgres,
    ServerListener,
    WorkspaceServices,
    Beichen,
    Workbench,
    PersonalListener,
}

const STAGES: [Stage; 6] = [
    Stage::Postgres,
    Stage::ServerListener,
    Stage::WorkspaceServices,
    Stage::Beichen,
    Stage::Workbench,
    Stage::PersonalListener,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Pending,
    Loading,
    Ready,
    Repair,
    Failed,
    Unavailable,
    Unknown,
    NotApplicable,
}

impl Status {
    pub(crate) fn from_result<T>(result: &Result<T, &'static str>) -> Self {
        if result.is_ok() {
            Self::Ready
        } else {
            Self::Failed
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Snapshot {
    pub generation: u64,
    pub stages: BTreeMap<Stage, Status>,
}

struct ScopedStartup {
    person_id: String,
    workbench_activation_proved: bool,
    workbench_skipped_for_repair: bool,
    snapshot: Snapshot,
}

impl ScopedStartup {
    fn matches_owner(&self, generation: u64, person_id: &str) -> bool {
        self.snapshot.generation == generation && self.person_id == person_id
    }

    fn workbench_recovery_pending(&self) -> bool {
        self.snapshot.stages[&Stage::Beichen] == Status::Ready
            && self.snapshot.stages[&Stage::Workbench] == Status::Unavailable
            && self.workbench_skipped_for_repair
    }
}

#[derive(Default)]
pub(crate) struct StartupProgress(Mutex<Option<ScopedStartup>>);

impl StartupProgress {
    pub(crate) fn begin(&self, generation: u64, person_id: &str) {
        if let Ok(mut state) = self.0.lock() {
            *state = Some(ScopedStartup {
                person_id: person_id.to_owned(),
                workbench_activation_proved: false,
                workbench_skipped_for_repair: false,
                snapshot: Snapshot {
                    generation,
                    stages: STAGES
                        .into_iter()
                        .map(|stage| (stage, Status::Pending))
                        .collect(),
                },
            });
        }
    }

    pub(crate) fn update(&self, generation: u64, stage: Stage, status: Status) -> bool {
        if matches!(
            (stage, status),
            (Stage::Beichen, Status::Repair) | (Stage::Workbench, Status::Ready)
        ) {
            return false;
        }
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        let Some(current) = state
            .as_mut()
            .filter(|run| run.snapshot.generation == generation)
        else {
            return false;
        };
        let previous = current.snapshot.stages[&stage];
        if previous == status
            || status == Status::Pending
            || !matches!(previous, Status::Pending | Status::Loading)
        {
            return false;
        }
        current.snapshot.stages.insert(stage, status);
        true
    }

    pub(crate) fn record_beichen_repair(&self, generation: u64, person_id: &str) -> bool {
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        let Some(run) = state
            .as_mut()
            .filter(|run| run.matches_owner(generation, person_id))
        else {
            return false;
        };
        if !matches!(
            run.snapshot.stages[&Stage::Beichen],
            Status::Pending | Status::Loading
        ) {
            return false;
        }
        run.snapshot.stages.insert(Stage::Beichen, Status::Repair);
        // Only an undispatched Workbench was skipped because of this repair.
        if run.snapshot.stages[&Stage::Workbench] == Status::Pending {
            run.snapshot
                .stages
                .insert(Stage::Workbench, Status::Unavailable);
            run.workbench_skipped_for_repair = true;
        }
        true
    }

    pub(crate) fn record_beichen_recovery(&self, generation: u64, person_id: &str) -> bool {
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        let Some(run) = state
            .as_mut()
            .filter(|run| run.matches_owner(generation, person_id))
        else {
            return false;
        };
        if run.snapshot.stages[&Stage::Beichen] != Status::Repair {
            return false;
        }
        run.snapshot.stages.insert(Stage::Beichen, Status::Ready);
        true
    }

    pub(crate) fn needs_beichen_recovery(&self, generation: u64, person_id: &str) -> bool {
        self.0.lock().ok().is_some_and(|state| {
            state.as_ref().is_some_and(|run| {
                run.matches_owner(generation, person_id)
                    && (run.snapshot.stages[&Stage::Beichen] == Status::Repair
                        || run.workbench_recovery_pending())
            })
        })
    }

    pub(crate) fn claim_workbench_loading(
        &self,
        generation: u64,
        person_id: &str,
        recovering: bool,
    ) -> bool {
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        let Some(run) = state
            .as_mut()
            .filter(|run| run.matches_owner(generation, person_id))
        else {
            return false;
        };
        let eligible = if recovering {
            run.workbench_recovery_pending()
        } else {
            run.snapshot.stages[&Stage::Workbench] == Status::Pending
        };
        if !eligible {
            return false;
        }
        run.workbench_skipped_for_repair = false;
        run.snapshot
            .stages
            .insert(Stage::Workbench, Status::Loading);
        true
    }

    pub(crate) fn record_workbench_activation(&self, generation: u64) {
        if let Ok(mut state) = self.0.lock()
            && let Some(current) = state
                .as_mut()
                .filter(|run| run.snapshot.generation == generation)
            && current.snapshot.stages[&Stage::Workbench] == Status::Loading
        {
            current.workbench_activation_proved = true;
        }
    }

    pub(crate) fn should_observe_workbench(&self, generation: u64, person_id: &str) -> bool {
        self.0.lock().ok().is_some_and(|state| {
            state.as_ref().is_some_and(|run| {
                run.matches_owner(generation, person_id) && observing_workbench(run, generation)
            })
        })
    }

    pub(crate) fn observe_workbench_phase(
        &self,
        generation: u64,
        phase: Option<ProcessPhase>,
    ) -> bool {
        let status = match phase {
            Some(ProcessPhase::Running) => Status::Ready,
            Some(ProcessPhase::RestartExhausted) => Status::Failed,
            Some(ProcessPhase::Stopped | ProcessPhase::Stopping) => Status::Unavailable,
            Some(ProcessPhase::Starting | ProcessPhase::RestartBackoff) | None => return false,
        };
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        let Some(run) = state
            .as_mut()
            .filter(|run| observing_workbench(run, generation))
        else {
            return false;
        };
        run.snapshot.stages.insert(Stage::Workbench, status);
        true
    }

    pub(crate) fn snapshot(&self, generation: u64, person_id: &str) -> Option<Snapshot> {
        self.0
            .lock()
            .ok()?
            .as_ref()
            .filter(|run| run.matches_owner(generation, person_id))
            .map(|run| run.snapshot.clone())
    }
}

fn observing_workbench(run: &ScopedStartup, generation: u64) -> bool {
    run.snapshot.generation == generation
        && run.workbench_activation_proved
        && run.snapshot.stages[&Stage::Workbench] == Status::Loading
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_startup_progress_is_owner_and_generation_bound_and_exposes_no_owner_details() {
        let progress = StartupProgress::default();
        progress.begin(1, "person-a");
        assert!(progress.update(1, Stage::Postgres, Status::Loading));
        assert!(progress.snapshot(1, "person-b").is_none());
        assert!(progress.snapshot(2, "person-a").is_none());
        progress.begin(2, "person-b");
        assert!(!progress.update(1, Stage::Postgres, Status::Ready));
        let snapshot = progress.snapshot(2, "person-b").unwrap();
        assert!(
            snapshot
                .stages
                .values()
                .all(|status| *status == Status::Pending)
        );
        let visible = serde_json::to_value(snapshot).unwrap();
        assert_eq!(visible.as_object().unwrap().len(), 2);
        assert_eq!(visible["stages"]["server_listener"], "pending");
        assert_eq!(visible["stages"].as_object().unwrap().len(), STAGES.len());
    }

    #[test]
    fn desktop_startup_progress_failure_is_distinct_from_inapplicability_and_unknown() {
        let progress = StartupProgress::default();
        progress.begin(1, "person");
        assert!(progress.update(1, Stage::Postgres, Status::Failed));
        assert!(!progress.update(1, Stage::Postgres, Status::Ready));
        assert!(progress.update(1, Stage::ServerListener, Status::Unavailable));
        assert!(progress.update(1, Stage::PersonalListener, Status::NotApplicable));
        assert!(progress.update(1, Stage::Beichen, Status::Unknown));
        let snapshot = progress.snapshot(1, "person").unwrap();
        assert_eq!(snapshot.stages[&Stage::Postgres], Status::Failed);
        assert_eq!(snapshot.stages[&Stage::ServerListener], Status::Unavailable);
        assert_eq!(
            snapshot.stages[&Stage::PersonalListener],
            Status::NotApplicable
        );
        assert_eq!(snapshot.stages[&Stage::Beichen], Status::Unknown);
        assert_eq!(snapshot.stages[&Stage::Workbench], Status::Pending);
    }

    #[test]
    fn desktop_startup_progress_workbench_core_only_does_not_complete_boot() {
        let progress = StartupProgress::default();
        progress.begin(1, "person");
        assert!(progress.update(1, Stage::Workbench, Status::Loading));
        assert!(!progress.update(1, Stage::Workbench, Status::Ready));
        assert!(!progress.observe_workbench_phase(1, Some(ProcessPhase::Running)));
        progress.record_workbench_activation(1);
        assert!(!progress.should_observe_workbench(1, "another-person"));
        assert!(progress.should_observe_workbench(1, "person"));
        assert!(!progress.observe_workbench_phase(1, Some(ProcessPhase::Starting)));
        assert!(!progress.observe_workbench_phase(1, Some(ProcessPhase::RestartBackoff)));
        assert!(!progress.observe_workbench_phase(1, None));
        assert_eq!(
            progress.snapshot(1, "person").unwrap().stages[&Stage::Workbench],
            Status::Loading
        );
        assert!(progress.observe_workbench_phase(1, Some(ProcessPhase::Running)));
        assert_eq!(
            progress.snapshot(1, "person").unwrap().stages[&Stage::Workbench],
            Status::Ready
        );

        progress.begin(2, "person");
        assert!(progress.update(2, Stage::Workbench, Status::Loading));
        progress.record_workbench_activation(1);
        assert!(!progress.observe_workbench_phase(1, Some(ProcessPhase::Running)));
        assert!(!progress.observe_workbench_phase(2, Some(ProcessPhase::Running)));
        progress.record_workbench_activation(2);
        assert!(progress.observe_workbench_phase(2, Some(ProcessPhase::RestartExhausted)));
        assert_eq!(
            progress.snapshot(2, "person").unwrap().stages[&Stage::Workbench],
            Status::Failed
        );
    }

    #[test]
    fn desktop_startup_progress_repair_resumes_workbench_in_the_same_generation() {
        let progress = StartupProgress::default();
        progress.begin(1, "person");
        assert!(progress.update(1, Stage::Beichen, Status::Loading));
        assert!(progress.record_beichen_repair(1, "person"));
        let repair = progress.snapshot(1, "person").unwrap();
        assert_eq!(repair.stages[&Stage::Beichen], Status::Repair);
        assert_eq!(repair.stages[&Stage::Workbench], Status::Unavailable);
        assert!(!progress.claim_workbench_loading(1, "person", true));

        assert!(progress.record_beichen_recovery(1, "person"));
        let recovered = progress.snapshot(1, "person").unwrap();
        assert_eq!(recovered.generation, repair.generation);
        assert_eq!(recovered.stages[&Stage::Beichen], Status::Ready);
        assert_eq!(recovered.stages[&Stage::Workbench], Status::Unavailable);
        // Recovery may be observed before the current shared owner is available.
        assert!(progress.needs_beichen_recovery(1, "person"));
        assert!(!progress.claim_workbench_loading(1, "person", false));
        assert!(progress.claim_workbench_loading(1, "person", true));
        assert!(!progress.needs_beichen_recovery(1, "person"));
        assert_eq!(
            progress.snapshot(1, "person").unwrap().stages[&Stage::Workbench],
            Status::Loading
        );

        assert!(!progress.observe_workbench_phase(1, Some(ProcessPhase::Running)));
        progress.record_workbench_activation(1);
        assert!(!progress.observe_workbench_phase(1, Some(ProcessPhase::Starting)));
        assert!(progress.observe_workbench_phase(1, Some(ProcessPhase::Running)));
        assert_eq!(
            progress.snapshot(1, "person").unwrap().stages[&Stage::Workbench],
            Status::Ready
        );
        assert!(!progress.record_beichen_recovery(1, "person"));
        assert!(!progress.claim_workbench_loading(1, "person", true));
    }

    #[test]
    fn desktop_startup_progress_recovery_claim_is_scoped_and_one_shot() {
        let progress = StartupProgress::default();
        progress.begin(1, "old-person");
        assert!(progress.record_beichen_repair(1, "old-person"));
        progress.begin(2, "person");
        assert!(progress.record_beichen_repair(2, "person"));
        for (generation, person) in [(1, "old-person"), (2, "old-person"), (1, "person")] {
            assert!(!progress.needs_beichen_recovery(generation, person));
            assert!(!progress.record_beichen_recovery(generation, person));
        }
        assert!(progress.record_beichen_recovery(2, "person"));
        for (generation, person) in [(1, "old-person"), (2, "old-person"), (1, "person")] {
            assert!(!progress.claim_workbench_loading(generation, person, true));
        }

        let notices = std::sync::Barrier::new(2);
        let claim = || {
            notices.wait();
            progress.claim_workbench_loading(2, "person", true)
        };
        let (first, second) = std::thread::scope(|scope| {
            let manual = scope.spawn(claim);
            let maintenance = scope.spawn(claim);
            (manual.join().unwrap(), maintenance.join().unwrap())
        });
        assert_ne!(first, second);
        assert!(!progress.claim_workbench_loading(2, "person", true));
    }

    #[test]
    fn desktop_startup_progress_recovery_preserves_independent_workbench_terminals() {
        let progress = StartupProgress::default();
        for (generation, phase, expected) in [
            (1, ProcessPhase::RestartExhausted, Status::Failed),
            (2, ProcessPhase::Stopped, Status::Unavailable),
        ] {
            progress.begin(generation, "person");
            assert!(progress.claim_workbench_loading(generation, "person", false));
            progress.record_workbench_activation(generation);
            assert!(progress.observe_workbench_phase(generation, Some(phase)));
            assert!(progress.record_beichen_repair(generation, "person"));
            assert!(progress.record_beichen_recovery(generation, "person"));
            assert!(!progress.needs_beichen_recovery(generation, "person"));
            assert!(!progress.claim_workbench_loading(generation, "person", true));
            assert!(!progress.observe_workbench_phase(generation, Some(ProcessPhase::Running)));
            assert_eq!(
                progress.snapshot(generation, "person").unwrap().stages[&Stage::Workbench],
                expected
            );
        }

        progress.begin(3, "person");
        assert!(progress.update(3, Stage::Workbench, Status::Unavailable));
        assert!(progress.record_beichen_repair(3, "person"));
        assert!(progress.record_beichen_recovery(3, "person"));
        assert!(!progress.claim_workbench_loading(3, "person", true));
    }

    #[test]
    fn desktop_startup_progress_recovery_does_not_reclaim_after_workbench_stops() {
        let progress = StartupProgress::default();
        progress.begin(1, "person");
        assert!(progress.record_beichen_repair(1, "person"));
        assert!(progress.record_beichen_recovery(1, "person"));
        assert!(progress.claim_workbench_loading(1, "person", true));
        progress.record_workbench_activation(1);
        assert!(progress.observe_workbench_phase(1, Some(ProcessPhase::Stopped)));

        assert!(!progress.needs_beichen_recovery(1, "person"));
        assert!(!progress.record_beichen_recovery(1, "person"));
        assert!(!progress.claim_workbench_loading(1, "person", true));
        assert!(!progress.observe_workbench_phase(1, Some(ProcessPhase::Running)));
        assert_eq!(
            progress.snapshot(1, "person").unwrap().stages[&Stage::Workbench],
            Status::Unavailable
        );
    }
}
