use serde::Serialize;
use std::{collections::BTreeMap, sync::Mutex};
use yichen_managed_sidecar::{ManagedSidecarHealthSnapshot, ManagedSidecarManager};
use yichen_runtime::{DesiredProcessState, ManagedProcessSnapshot, ProcessHealth, ProcessPhase};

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
    ConfigurationOnly,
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

pub(crate) struct WorkbenchStartupActivation {
    pub manager_instance_ref: String,
    pub retry_error: Option<&'static str>,
}

impl WorkbenchStartupActivation {
    pub(crate) fn from_attempt(
        manager_instance_ref: &str,
        snapshot: &ManagedProcessSnapshot,
        result: Result<(), &'static str>,
    ) -> Result<Self, &'static str> {
        let retry_error = match result {
            Ok(()) => None,
            Err(code)
                if snapshot.desired == DesiredProcessState::Running
                    && snapshot.phase == ProcessPhase::RestartBackoff
                    && snapshot.next_restart_at_ms.is_some() =>
            {
                Some(code)
            }
            Err(code) => return Err(code),
        };
        Ok(Self {
            manager_instance_ref: manager_instance_ref.to_owned(),
            retry_error,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkbenchStartupObservation {
    Loading,
    Ready,
    ConfigurationOnly,
    Failed,
    Stopped,
}

impl WorkbenchStartupObservation {
    pub(crate) fn from_manager(
        manager: &ManagedSidecarManager,
        fixed_routes: Option<Result<(), &'static str>>,
        diagnostic_code: Option<&'static str>,
    ) -> Option<Self> {
        let snapshot = manager.snapshot();
        if snapshot.desired == DesiredProcessState::Stopped {
            return Some(Self::Stopped);
        }
        match snapshot.phase {
            ProcessPhase::Starting | ProcessPhase::RestartBackoff => Some(Self::Loading),
            ProcessPhase::RestartExhausted => Some(Self::Failed),
            ProcessPhase::Stopped | ProcessPhase::Stopping => Some(Self::Stopped),
            ProcessPhase::Running => match fixed_routes {
                Some(Err(_)) => Some(Self::Failed),
                Some(Ok(()))
                    if snapshot.health == ProcessHealth::Healthy && diagnostic_code.is_none() =>
                {
                    Self::from_ready_health(
                        manager.last_health_snapshot()?,
                        manager.worker_generation(),
                    )
                }
                _ => None,
            },
        }
    }

    fn from_ready_health(
        health: &ManagedSidecarHealthSnapshot,
        worker_generation: u64,
    ) -> Option<Self> {
        if health.worker_generation != worker_generation || health.status != "ready" {
            return None;
        }
        match health.payload.as_object()?.get("chat") {
            None => Some(Self::Ready),
            Some(chat)
                if chat["status"] == "unconfigured"
                    && chat["diagnostic_code"] == "llm.workbench.chat_unconfigured" =>
            {
                Some(Self::ConfigurationOnly)
            }
            Some(_) => None,
        }
    }

    fn status(self) -> Status {
        match self {
            Self::Loading => Status::Loading,
            Self::Ready => Status::Ready,
            Self::ConfigurationOnly => Status::ConfigurationOnly,
            Self::Failed => Status::Failed,
            Self::Stopped => Status::Unavailable,
        }
    }
}

struct ScopedStartup {
    person_id: String,
    workbench_manager_ref: Option<String>,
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

    fn workbench_observation_manager(&self) -> Option<&str> {
        matches!(
            self.snapshot.stages[&Stage::Workbench],
            Status::Loading | Status::ConfigurationOnly
        )
        .then_some(self.workbench_manager_ref.as_deref())
        .flatten()
    }
}

#[derive(Default)]
pub(crate) struct StartupProgress(Mutex<Option<ScopedStartup>>);

impl StartupProgress {
    pub(crate) fn begin(&self, generation: u64, person_id: &str) {
        if let Ok(mut state) = self.0.lock() {
            *state = Some(ScopedStartup {
                person_id: person_id.to_owned(),
                workbench_manager_ref: None,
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
            (Stage::Beichen, Status::Repair)
                | (Stage::Workbench, Status::Ready)
                | (_, Status::ConfigurationOnly)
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

    pub(crate) fn record_workbench_activation(
        &self,
        generation: u64,
        person_id: &str,
        manager_instance_ref: String,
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
        if run.snapshot.stages[&Stage::Workbench] != Status::Loading
            || run.workbench_manager_ref.is_some()
        {
            return false;
        }
        run.workbench_manager_ref = Some(manager_instance_ref);
        true
    }

    pub(crate) fn workbench_observation_manager(
        &self,
        generation: u64,
        person_id: &str,
    ) -> Option<String> {
        self.0
            .lock()
            .ok()?
            .as_ref()
            .filter(|run| run.matches_owner(generation, person_id))?
            .workbench_observation_manager()
            .map(str::to_owned)
    }

    pub(crate) fn observe_workbench(
        &self,
        generation: u64,
        person_id: &str,
        manager_instance_ref: &str,
        observation: WorkbenchStartupObservation,
    ) -> bool {
        let status = observation.status();
        let Ok(mut state) = self.0.lock() else {
            return false;
        };
        let Some(run) = state.as_mut().filter(|run| {
            run.matches_owner(generation, person_id)
                && run.workbench_observation_manager() == Some(manager_instance_ref)
        }) else {
            return false;
        };
        if run.snapshot.stages[&Stage::Workbench] == status {
            return false;
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use WorkbenchStartupObservation as Observation;
    use yichen_runtime::ManagedProcessId;

    const MANAGER: &str = "manager-for-this-boot";

    fn bind_manager(progress: &StartupProgress, generation: u64) -> bool {
        progress.record_workbench_activation(generation, "person", MANAGER.to_owned())
    }

    fn observe(progress: &StartupProgress, generation: u64, observation: Observation) -> bool {
        progress.observe_workbench(generation, "person", MANAGER, observation)
    }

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
        assert!(progress.claim_workbench_loading(1, "person", false));
        assert!(!progress.update(1, Stage::Workbench, Status::Ready));
        assert!(!progress.update(1, Stage::Workbench, Status::ConfigurationOnly));
        assert!(!observe(&progress, 1, Observation::Ready));
        assert!(!progress.record_workbench_activation(1, "another-person", MANAGER.to_owned()));
        assert!(bind_manager(&progress, 1));
        assert!(!bind_manager(&progress, 1));
        assert_eq!(
            progress.workbench_observation_manager(1, "another-person"),
            None
        );
        assert_eq!(
            progress
                .workbench_observation_manager(1, "person")
                .as_deref(),
            Some(MANAGER)
        );
        assert!(!progress.observe_workbench(1, "person", "previous-manager", Observation::Ready));
        assert!(!progress.observe_workbench(1, "another-person", MANAGER, Observation::Ready));
        assert!(!observe(&progress, 1, Observation::Loading));
        assert_eq!(
            progress.snapshot(1, "person").unwrap().stages[&Stage::Workbench],
            Status::Loading
        );
        assert!(observe(&progress, 1, Observation::Ready));
        assert_eq!(
            progress.snapshot(1, "person").unwrap().stages[&Stage::Workbench],
            Status::Ready
        );

        progress.begin(2, "person");
        assert!(progress.claim_workbench_loading(2, "person", false));
        assert!(!bind_manager(&progress, 1));
        assert!(!observe(&progress, 1, Observation::Ready));
        assert!(!observe(&progress, 2, Observation::Ready));
        assert!(bind_manager(&progress, 2));
        assert!(observe(&progress, 2, Observation::Failed));
        assert_eq!(
            progress.snapshot(2, "person").unwrap().stages[&Stage::Workbench],
            Status::Failed
        );
    }

    #[test]
    fn desktop_startup_progress_timeout_remains_observable_only_with_an_owned_retry() {
        let mut process = ManagedProcessSnapshot {
            process_id: ManagedProcessId::new("llm.workbench.sidecar").unwrap(),
            desired: DesiredProcessState::Running,
            phase: ProcessPhase::RestartBackoff,
            health: ProcessHealth::Unhealthy,
            operating_system_pid: None,
            restart_attempts_in_window: 1,
            next_restart_at_ms: Some(100),
            stop_reason: None,
            last_exit: None,
        };
        let error = "llm.workbench.protocol_timed_out";
        let activation =
            WorkbenchStartupActivation::from_attempt(MANAGER, &process, Err(error)).unwrap();
        assert_eq!(activation.retry_error, Some(error));

        let progress = StartupProgress::default();
        progress.begin(1, "person");
        assert!(progress.claim_workbench_loading(1, "person", false));
        assert!(progress.record_workbench_activation(1, "person", activation.manager_instance_ref));
        assert!(!observe(&progress, 1, Observation::Loading));
        assert_eq!(
            progress.snapshot(1, "person").unwrap().stages[&Stage::Workbench],
            Status::Loading
        );
        assert!(observe(&progress, 1, Observation::Ready));
        assert_eq!(
            progress.snapshot(1, "person").unwrap().stages[&Stage::Workbench],
            Status::Ready
        );

        process.next_restart_at_ms = None;
        assert_eq!(
            WorkbenchStartupActivation::from_attempt(MANAGER, &process, Err(error)).err(),
            Some(error)
        );
        process.next_restart_at_ms = Some(100);
        process.desired = DesiredProcessState::Stopped;
        assert_eq!(
            WorkbenchStartupActivation::from_attempt(MANAGER, &process, Err(error)).err(),
            Some(error)
        );
        process.desired = DesiredProcessState::Running;
        for phase in [
            ProcessPhase::Starting,
            ProcessPhase::Running,
            ProcessPhase::RestartExhausted,
        ] {
            process.phase = phase;
            assert_eq!(
                WorkbenchStartupActivation::from_attempt(MANAGER, &process, Err(error)).err(),
                Some(error)
            );
        }
        progress.begin(2, "person");
        assert!(progress.claim_workbench_loading(2, "person", false));
        assert!(progress.update(2, Stage::Workbench, Status::Failed));
        assert!(!bind_manager(&progress, 2));
        assert!(!observe(&progress, 2, Observation::Ready));
    }

    #[test]
    fn desktop_startup_progress_configuration_only_can_advance_but_is_not_ready() {
        let mut health = ManagedSidecarHealthSnapshot {
            observed_at_unix_ms: 1,
            worker_generation: 2,
            status: "ready".to_owned(),
            protocol: "yichen.llm-workbench-sidecar.v2".to_owned(),
            bootstrap_contract: None,
            worker_mode: None,
            runtime_state: None,
            data_generation: None,
            stage: None,
            progress_sequence: None,
            incident_id: None,
            diagnostic_code: None,
            shared_services_ready: false,
            payload: serde_json::json!({"chat": {
                "status": "unconfigured", "diagnostic_code": "llm.workbench.chat_unconfigured",
            }}),
        };
        assert_eq!(Observation::from_ready_health(&health, 1), None);
        let no_chat = Observation::from_ready_health(&health, 2).unwrap();
        assert_eq!(no_chat, Observation::ConfigurationOnly);
        health.payload["chat"]["diagnostic_code"] = serde_json::Value::Null;
        assert_eq!(Observation::from_ready_health(&health, 2), None);
        health.payload = serde_json::json!({});
        health.status = "starting".to_owned();
        assert_eq!(Observation::from_ready_health(&health, 2), None);
        health.status = "ready".to_owned();

        let progress = StartupProgress::default();
        progress.begin(1, "person");
        assert!(progress.claim_workbench_loading(1, "person", false));
        assert!(bind_manager(&progress, 1));
        assert!(observe(&progress, 1, no_chat));
        let snapshot = serde_json::to_value(progress.snapshot(1, "person").unwrap()).unwrap();
        assert_eq!(snapshot["stages"]["workbench"], "configuration_only");
        assert!(!observe(&progress, 1, no_chat));
        assert!(observe(&progress, 1, Observation::Loading));
        assert!(observe(&progress, 1, no_chat));
        let ready = Observation::from_ready_health(&health, 2).unwrap();
        assert_eq!(ready, Observation::Ready);
        assert!(observe(&progress, 1, ready));
        assert!(!observe(&progress, 1, no_chat));
    }

    #[cfg(windows)]
    #[test]
    fn desktop_startup_progress_observes_real_managed_retry_of_a_protocol_fixture() {
        use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
        use yichen_contracts::{
            SIDECAR_PROTOCOL_VERSION, SidecarHelloAccepted, SidecarOutboundFrame,
        };
        use yichen_managed_sidecar::{
            ManagedSidecarConfig, ManagedSidecarErrorKind, ManagedSidecarProfile,
        };
        use yichen_runtime::StopReason;

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "yichen-workbench-startup-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        let program = root.join("program");
        let resources = program.join("_internal");
        std::fs::create_dir_all(&resources).unwrap();
        let accepted = serde_json::to_string(&SidecarOutboundFrame::HelloAccepted(
            SidecarHelloAccepted::current(),
        ))
        .unwrap();
        // The first worker accepts hello, but gives no health response. Its replacement is NoChat.
        let script = format!(
            r#"$ErrorActionPreference = 'Stop'
$marker = Join-Path $PSScriptRoot 'first-worker'
$first = -not [IO.File]::Exists($marker)
if ($first) {{ [IO.File]::WriteAllText($marker, 'started') }}
while ($null -ne ($line = [Console]::In.ReadLine())) {{
  $frame = $line | ConvertFrom-Json
  if ($frame.type -eq 'hello') {{
    if ($frame.session_token -ne $env:YICHEN_MOCK_WORKBENCH_TOKEN) {{ exit 23 }}
    [Console]::Out.WriteLine('{accepted}')
  }} elseif ($frame.type -eq 'shutdown') {{
    break
  }} elseif ($frame.type -eq 'request' -and $frame.operation -eq 'system.health') {{
    if ($first) {{ continue }}
    $health = @{{ protocol='yichen.llm-workbench-sidecar.v2'; status='ready';
      chat=@{{ status='unconfigured'; diagnostic_code='llm.workbench.chat_unconfigured' }} }}
    $reply = @{{ type='result'; protocol_version={SIDECAR_PROTOCOL_VERSION}; request_id=$frame.request_id; sequence=1; payload=$health }}
    [Console]::Out.WriteLine(($reply | ConvertTo-Json -Depth 8 -Compress))
  }} else {{ exit 24 }}
}}
"#
        );
        std::fs::write(program.join("fixture.ps1"), script).unwrap();
        let executable = program.join("fixture.cmd");
        std::fs::write(&executable, "@echo off\r\npwsh.exe -NoLogo -NoProfile -NonInteractive -File \"%~dp0fixture.ps1\"\r\n").unwrap();
        let profile = ManagedSidecarProfile::new(
            "llm.workbench.sidecar",
            "YICHEN_MOCK_WORKBENCH_TOKEN",
            "yichen.llm-workbench-sidecar.v2",
            "llm.workbench",
        )
        .unwrap()
        .with_staged_runtime_startup(Duration::from_secs(60))
        .unwrap();
        let config =
            ManagedSidecarConfig::new(profile, executable, resources, root.join("data")).unwrap();
        let mut manager = ManagedSidecarManager::new(config).unwrap();

        let error = manager
            .start()
            .expect_err("first mock worker withheld health");
        assert!(matches!(
            error.kind(),
            ManagedSidecarErrorKind::ProtocolTimedOut
                | ManagedSidecarErrorKind::HealthCheckTimedOut
        ));
        assert_eq!(manager.snapshot().phase, ProcessPhase::RestartBackoff);
        let initial_worker = manager.worker_generation();
        let activation = WorkbenchStartupActivation::from_attempt(
            MANAGER,
            manager.snapshot(),
            Err("llm.workbench.protocol_timed_out"),
        )
        .unwrap();
        let progress = StartupProgress::default();
        progress.begin(1, "person");
        assert!(progress.claim_workbench_loading(1, "person", false));
        assert!(progress.record_workbench_activation(1, "person", activation.manager_instance_ref));
        assert_eq!(
            Observation::from_manager(&manager, None, None),
            Some(Observation::Loading)
        );

        let deadline = Instant::now() + Duration::from_secs(15);
        while manager.snapshot().phase != ProcessPhase::Running {
            assert!(
                Instant::now() < deadline,
                "mock worker retry did not recover"
            );
            manager.maintain().unwrap();
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(manager.worker_generation(), initial_worker + 1);
        assert_eq!(
            Observation::from_manager(&manager, None, None),
            None,
            "routes not proved"
        );
        let observation = Observation::from_manager(&manager, Some(Ok(())), None).unwrap();
        assert_eq!(observation, Observation::ConfigurationOnly);
        assert!(observe(&progress, 1, observation));
        manager.stop(StopReason::UserRequest).unwrap();
        assert!(observe(
            &progress,
            1,
            Observation::from_manager(&manager, None, None).unwrap()
        ));
        assert_eq!(
            progress.snapshot(1, "person").unwrap().stages[&Stage::Workbench],
            Status::Unavailable
        );
        assert!(!observe(&progress, 1, observation));
        std::fs::remove_dir_all(root).unwrap();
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

        assert!(!observe(&progress, 1, Observation::Ready));
        assert!(bind_manager(&progress, 1));
        assert!(!observe(&progress, 1, Observation::Loading));
        assert!(observe(&progress, 1, Observation::Ready));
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
        for (generation, observation, expected) in [
            (1, Observation::Failed, Status::Failed),
            (2, Observation::Stopped, Status::Unavailable),
        ] {
            progress.begin(generation, "person");
            assert!(progress.claim_workbench_loading(generation, "person", false));
            assert!(bind_manager(&progress, generation));
            assert!(observe(&progress, generation, observation));
            assert!(progress.record_beichen_repair(generation, "person"));
            assert!(progress.record_beichen_recovery(generation, "person"));
            assert!(!progress.needs_beichen_recovery(generation, "person"));
            assert!(!progress.claim_workbench_loading(generation, "person", true));
            assert!(!observe(&progress, generation, Observation::Ready));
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
        assert!(!bind_manager(&progress, 3));
        assert!(!observe(&progress, 3, Observation::Ready));
    }

    #[test]
    fn desktop_startup_progress_recovery_does_not_reclaim_after_workbench_stops() {
        let progress = StartupProgress::default();
        progress.begin(1, "person");
        assert!(progress.record_beichen_repair(1, "person"));
        assert!(progress.record_beichen_recovery(1, "person"));
        assert!(progress.claim_workbench_loading(1, "person", true));
        assert!(bind_manager(&progress, 1));
        assert!(observe(&progress, 1, Observation::ConfigurationOnly));
        assert!(observe(&progress, 1, Observation::Stopped));

        assert!(!progress.needs_beichen_recovery(1, "person"));
        assert!(!progress.record_beichen_recovery(1, "person"));
        assert!(!progress.claim_workbench_loading(1, "person", true));
        assert!(!observe(&progress, 1, Observation::Ready));
        assert_eq!(
            progress.snapshot(1, "person").unwrap().stages[&Stage::Workbench],
            Status::Unavailable
        );
    }
}
