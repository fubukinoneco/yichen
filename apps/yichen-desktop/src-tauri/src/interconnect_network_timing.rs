use std::cell::Cell;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const NETWORK_TIMING_SCHEMA_VERSION: u16 = 1;
const NETWORK_TIMING_TTL: Duration = Duration::from_secs(10 * 60);
const NETWORK_TIMING_MAX_STAGE_RECORDS: usize = 64;
const NETWORK_TIMING_BUSY: &str = "interconnect.network_timing.busy";
const NETWORK_TIMING_INVALID_SCOPE: &str = "interconnect.network_timing.scope_invalid";
const NETWORK_TIMING_UNAVAILABLE: &str = "interconnect.network_timing.unavailable";
const NETWORK_TIMING_CAPACITY: &str = "interconnect.network_timing.capacity_exceeded";
const NETWORK_TIMING_STAGE_FAILED: &str = "interconnect.network_timing.stage_failed";
const NETWORK_TIMING_INCOMPLETE: &str = "interconnect.network_timing.incomplete";

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkTimingArmRequest {}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkTimingReadRequest {
    pub command_id: String,
}

#[must_use]
pub fn valid_network_timing_command_id(value: &str) -> bool {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if value.len() > 128 || !(first.is_ascii_alphanumeric() || first == b'_') {
        return false;
    }
    bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':' | b'-'))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkTimingCaptureState {
    Armed,
    Recording,
    Completed,
    Failed,
    Expired,
    NotObserved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkTimingStage {
    TransactionLease,
    Recovery,
    SettingsStatus,
    RevisionCheck,
    ListenerPlan,
    ServerAuthorization,
    FirewallInspect,
    JournalPersist,
    ListenersStop,
    FirewallMigrate,
    SettingsPersist,
    LicenseReissue,
    ListenersRestart,
    Rollback,
    JournalClear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkTimingStageStatus {
    Started,
    Succeeded,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NetworkTimingStageRecord {
    pub stage: NetworkTimingStage,
    pub status: NetworkTimingStageStatus,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NetworkTimingSnapshot {
    pub schema_version: u16,
    pub state: NetworkTimingCaptureState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    pub stages: Vec<NetworkTimingStageRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personal_changed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_changed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart_personal: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart_server: Option<bool>,
}

pub struct NetworkTimingState {
    capture: Mutex<Option<NetworkTimingCapture>>,
}

impl Default for NetworkTimingState {
    fn default() -> Self {
        Self {
            capture: Mutex::new(None),
        }
    }
}

impl NetworkTimingState {
    pub fn arm(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<NetworkTimingSnapshot, &'static str> {
        self.arm_at(person_id, workspace_id, Instant::now())
    }

    pub fn read(
        &self,
        person_id: &str,
        workspace_id: &str,
        exact_command_id: &str,
    ) -> Result<NetworkTimingSnapshot, &'static str> {
        self.read_at(person_id, workspace_id, exact_command_id, Instant::now())
    }

    pub(crate) fn begin(
        &self,
        person_id: &str,
        workspace_id: &str,
        command_id: &str,
        trace_id: &str,
    ) -> Option<NetworkTimingRecorder<'_>> {
        self.begin_at(
            person_id,
            workspace_id,
            command_id,
            trace_id,
            Instant::now(),
        )
    }

    fn arm_at(
        &self,
        person_id: &str,
        workspace_id: &str,
        now: Instant,
    ) -> Result<NetworkTimingSnapshot, &'static str> {
        if !valid_scope_id(person_id) || !valid_scope_id(workspace_id) {
            return Err(NETWORK_TIMING_INVALID_SCOPE);
        }
        let mut slot = self
            .capture
            .lock()
            .map_err(|_| NETWORK_TIMING_UNAVAILABLE)?;
        if let Some(capture) = slot.as_mut() {
            capture.expire(now);
            if matches!(
                capture.state,
                NetworkTimingCaptureState::Armed | NetworkTimingCaptureState::Recording
            ) {
                return Err(NETWORK_TIMING_BUSY);
            }
        }
        let capture = NetworkTimingCapture::armed(person_id, workspace_id, now);
        let snapshot = capture.snapshot(now);
        *slot = Some(capture);
        Ok(snapshot)
    }

    fn read_at(
        &self,
        person_id: &str,
        workspace_id: &str,
        exact_command_id: &str,
        now: Instant,
    ) -> Result<NetworkTimingSnapshot, &'static str> {
        let mut slot = self
            .capture
            .lock()
            .map_err(|_| NETWORK_TIMING_UNAVAILABLE)?;
        let Some(capture) = slot.as_mut() else {
            return Ok(NetworkTimingSnapshot::not_observed());
        };
        if !capture.matches_scope(person_id, workspace_id) {
            return Ok(NetworkTimingSnapshot::not_observed());
        }
        capture.expire(now);
        if capture.command_id.as_deref() != Some(exact_command_id) {
            return Ok(NetworkTimingSnapshot::not_observed());
        }
        Ok(capture.snapshot(now))
    }

    fn begin_at(
        &self,
        person_id: &str,
        workspace_id: &str,
        command_id: &str,
        trace_id: &str,
        now: Instant,
    ) -> Option<NetworkTimingRecorder<'_>> {
        if command_id.is_empty() || trace_id.is_empty() {
            return None;
        }
        let mut slot = self.capture.try_lock().ok()?;
        let capture = slot.as_mut()?;
        capture.expire(now);
        if capture.state != NetworkTimingCaptureState::Armed
            || !capture.matches_scope(person_id, workspace_id)
        {
            return None;
        }
        capture.state = NetworkTimingCaptureState::Recording;
        capture.command_id = Some(command_id.to_owned());
        capture.trace_id = Some(trace_id.to_owned());
        capture.started_at = now;
        capture.elapsed_ms = None;
        Some(NetworkTimingRecorder {
            state: self,
            command_id: command_id.to_owned(),
            capture_failed: Cell::new(false),
            finished: false,
        })
    }

    fn record(
        &self,
        command_id: &str,
        stage: NetworkTimingStage,
        status: NetworkTimingStageStatus,
        error_code: Option<&str>,
        now: Instant,
    ) -> bool {
        let Ok(mut slot) = self.capture.try_lock() else {
            return false;
        };
        let Some(capture) = slot.as_mut() else {
            return false;
        };
        capture.expire(now);
        if capture.state != NetworkTimingCaptureState::Recording
            || capture.command_id.as_deref() != Some(command_id)
        {
            return false;
        }
        if capture.stages.len() >= NETWORK_TIMING_MAX_STAGE_RECORDS {
            capture.state = NetworkTimingCaptureState::Failed;
            capture.error_code = Some(NETWORK_TIMING_CAPACITY);
            capture.elapsed_ms = Some(elapsed_ms(capture.started_at, now));
            return false;
        }
        let safe_error = error_code.map(safe_error_code);
        if status == NetworkTimingStageStatus::Failed {
            capture.error_code = safe_error;
        }
        capture.stages.push(NetworkTimingStageRecord {
            stage,
            status,
            elapsed_ms: elapsed_ms(capture.started_at, now),
            error_code: safe_error,
        });
        true
    }

    fn set_flags(
        &self,
        command_id: &str,
        personal_changed: bool,
        server_changed: bool,
        restart_personal: bool,
        restart_server: bool,
    ) -> bool {
        let Ok(mut slot) = self.capture.try_lock() else {
            return false;
        };
        let Some(capture) = slot.as_mut() else {
            return false;
        };
        if capture.state == NetworkTimingCaptureState::Recording
            && capture.command_id.as_deref() == Some(command_id)
        {
            capture.personal_changed = Some(personal_changed);
            capture.server_changed = Some(server_changed);
            capture.restart_personal = Some(restart_personal);
            capture.restart_server = Some(restart_server);
            true
        } else {
            false
        }
    }

    fn finish(
        &self,
        command_id: &str,
        state: NetworkTimingCaptureState,
        error_code: Option<&str>,
        now: Instant,
    ) -> bool {
        let Ok(mut slot) = self.capture.try_lock() else {
            return false;
        };
        let Some(capture) = slot.as_mut() else {
            return true;
        };
        capture.expire(now);
        if capture.command_id.as_deref() != Some(command_id)
            || capture.state != NetworkTimingCaptureState::Recording
        {
            return true;
        }
        capture.state = state;
        capture.elapsed_ms = Some(elapsed_ms(capture.started_at, now));
        if let Some(error_code) = error_code {
            if error_code != NETWORK_TIMING_INCOMPLETE || capture.error_code.is_none() {
                capture.error_code = Some(safe_error_code(error_code));
            }
        }
        true
    }
}

pub(crate) struct NetworkTimingRecorder<'a> {
    state: &'a NetworkTimingState,
    command_id: String,
    capture_failed: Cell<bool>,
    finished: bool,
}

impl NetworkTimingRecorder<'_> {
    pub(crate) fn observe<T>(
        &self,
        stage: NetworkTimingStage,
        operation: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let started = self.state.record(
            &self.command_id,
            stage,
            NetworkTimingStageStatus::Started,
            None,
            Instant::now(),
        );
        if !started {
            self.capture_failed.set(true);
        }
        match operation() {
            Ok(value) => {
                if started
                    && !self.state.record(
                        &self.command_id,
                        stage,
                        NetworkTimingStageStatus::Succeeded,
                        None,
                        Instant::now(),
                    )
                {
                    self.capture_failed.set(true);
                }
                Ok(value)
            }
            Err(error) => {
                if started
                    && !self.state.record(
                        &self.command_id,
                        stage,
                        NetworkTimingStageStatus::Failed,
                        Some(error),
                        Instant::now(),
                    )
                {
                    self.capture_failed.set(true);
                }
                Err(error)
            }
        }
    }

    pub(crate) fn set_flags(
        &self,
        personal_changed: bool,
        server_changed: bool,
        restart_personal: bool,
        restart_server: bool,
    ) {
        if !self.state.set_flags(
            &self.command_id,
            personal_changed,
            server_changed,
            restart_personal,
            restart_server,
        ) {
            self.capture_failed.set(true);
        }
    }

    pub(crate) fn complete(&mut self) {
        let (state, error_code) = if self.capture_failed.get() {
            (
                NetworkTimingCaptureState::Failed,
                Some(NETWORK_TIMING_UNAVAILABLE),
            )
        } else {
            (NetworkTimingCaptureState::Completed, None)
        };
        self.finished = self
            .state
            .finish(&self.command_id, state, error_code, Instant::now());
    }

    pub(crate) fn fail(&mut self, error_code: &str) {
        self.finished = self.state.finish(
            &self.command_id,
            NetworkTimingCaptureState::Failed,
            Some(error_code),
            Instant::now(),
        );
    }
}

impl Drop for NetworkTimingRecorder<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.state.finish(
                &self.command_id,
                NetworkTimingCaptureState::Failed,
                Some(NETWORK_TIMING_INCOMPLETE),
                Instant::now(),
            );
        }
    }
}

struct NetworkTimingCapture {
    person_id: String,
    workspace_id: String,
    state: NetworkTimingCaptureState,
    expires_at: Instant,
    started_at: Instant,
    command_id: Option<String>,
    trace_id: Option<String>,
    elapsed_ms: Option<u64>,
    stages: Vec<NetworkTimingStageRecord>,
    error_code: Option<&'static str>,
    personal_changed: Option<bool>,
    server_changed: Option<bool>,
    restart_personal: Option<bool>,
    restart_server: Option<bool>,
}

impl NetworkTimingCapture {
    fn armed(person_id: &str, workspace_id: &str, now: Instant) -> Self {
        Self {
            person_id: person_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
            state: NetworkTimingCaptureState::Armed,
            expires_at: now + NETWORK_TIMING_TTL,
            started_at: now,
            command_id: None,
            trace_id: None,
            elapsed_ms: None,
            stages: Vec::with_capacity(32),
            error_code: None,
            personal_changed: None,
            server_changed: None,
            restart_personal: None,
            restart_server: None,
        }
    }

    fn matches_scope(&self, person_id: &str, workspace_id: &str) -> bool {
        self.person_id == person_id && self.workspace_id == workspace_id
    }

    fn expire(&mut self, now: Instant) {
        if now >= self.expires_at && self.state != NetworkTimingCaptureState::Expired {
            self.state = NetworkTimingCaptureState::Expired;
            self.elapsed_ms = Some(elapsed_ms(self.started_at, now));
            self.command_id = None;
            self.trace_id = None;
            self.stages.clear();
            self.error_code = None;
            self.personal_changed = None;
            self.server_changed = None;
            self.restart_personal = None;
            self.restart_server = None;
        }
    }

    fn snapshot(&self, now: Instant) -> NetworkTimingSnapshot {
        let elapsed = self.elapsed_ms.or_else(|| {
            matches!(
                self.state,
                NetworkTimingCaptureState::Armed | NetworkTimingCaptureState::Recording
            )
            .then(|| elapsed_ms(self.started_at, now))
        });
        NetworkTimingSnapshot {
            schema_version: NETWORK_TIMING_SCHEMA_VERSION,
            state: self.state,
            command_id: self.command_id.clone(),
            trace_id: self.trace_id.clone(),
            elapsed_ms: elapsed,
            stages: self.stages.clone(),
            error_code: self.error_code,
            personal_changed: self.personal_changed,
            server_changed: self.server_changed,
            restart_personal: self.restart_personal,
            restart_server: self.restart_server,
        }
    }
}

impl NetworkTimingSnapshot {
    fn not_observed() -> Self {
        Self {
            schema_version: NETWORK_TIMING_SCHEMA_VERSION,
            state: NetworkTimingCaptureState::NotObserved,
            command_id: None,
            trace_id: None,
            elapsed_ms: None,
            stages: Vec::new(),
            error_code: None,
            personal_changed: None,
            server_changed: None,
            restart_personal: None,
            restart_server: None,
        }
    }
}

fn valid_scope_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

fn elapsed_ms(started: Instant, now: Instant) -> u64 {
    u64::try_from(now.saturating_duration_since(started).as_millis()).unwrap_or(u64::MAX)
}

fn safe_error_code(error: &str) -> &'static str {
    match error {
        "interconnect.network.revision_conflict" => "interconnect.network.revision_conflict",
        "interconnect.network.port_conflict" => "interconnect.network.port_conflict",
        "interconnect.network.personal_port_locked" => "interconnect.network.personal_port_locked",
        "interconnect.network.server_port_locked" => "interconnect.network.server_port_locked",
        "interconnect.network.port_unavailable" => "interconnect.network.port_unavailable",
        "interconnect.network.busy" => "interconnect.network.busy",
        "interconnect.network.settings_invalid" => "interconnect.network.settings_invalid",
        "interconnect.network.settings_unavailable" => "interconnect.network.settings_unavailable",
        "interconnect.network.listener_restart_failed" => {
            "interconnect.network.listener_restart_failed"
        }
        "interconnect.network.rollback_failed" => "interconnect.network.rollback_failed",
        "interconnect.network.recovery_required" => "interconnect.network.recovery_required",
        "interconnect.network.recovery_unavailable" => "interconnect.network.recovery_unavailable",
        "interconnect.network.recovery_invalid" => "interconnect.network.recovery_invalid",
        "interconnect.network.recovery_failed" => "interconnect.network.recovery_failed",
        "interconnect.network.server_port_change_remote_dependents" => {
            "interconnect.network.server_port_change_remote_dependents"
        }
        "server.owner_authentication_required" => "server.owner_authentication_required",
        "server.membership_unavailable" => "server.membership_unavailable",
        "server.registration_unavailable" => "server.registration_unavailable",
        "server.license_candidate_update_failed" => "server.license_candidate_update_failed",
        "windows.firewall.query_timeout" => "windows.firewall.query_timeout",
        "windows.firewall.query_failed" => "windows.firewall.query_failed",
        "windows.firewall.elevation_denied" => "windows.firewall.elevation_denied",
        "windows.firewall.apply_timeout" => "windows.firewall.apply_timeout",
        "windows.firewall.apply_failed" => "windows.firewall.apply_failed",
        "windows.firewall.operation_busy" => "windows.firewall.operation_busy",
        "windows.firewall.operation_unavailable" => "windows.firewall.operation_unavailable",
        "windows.firewall.rollback_failed" => "windows.firewall.rollback_failed",
        NETWORK_TIMING_CAPACITY => NETWORK_TIMING_CAPACITY,
        NETWORK_TIMING_INCOMPLETE => NETWORK_TIMING_INCOMPLETE,
        NETWORK_TIMING_UNAVAILABLE => NETWORK_TIMING_UNAVAILABLE,
        NETWORK_TIMING_STAGE_FAILED => NETWORK_TIMING_STAGE_FAILED,
        _ => NETWORK_TIMING_STAGE_FAILED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERSON: &str = "person-test";
    const WORKSPACE: &str = "workspace-test";
    const COMMAND: &str = "command-test";
    const TRACE: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn unarmed_state_does_not_observe_updates() {
        let state = NetworkTimingState::default();
        assert!(state.begin(PERSON, WORKSPACE, COMMAND, TRACE).is_none());
        assert_eq!(
            state.read(PERSON, WORKSPACE, COMMAND).expect("read").state,
            NetworkTimingCaptureState::NotObserved
        );
    }

    #[test]
    fn arm_is_scope_bound_and_does_not_replace_an_active_capture() {
        let state = NetworkTimingState::default();
        assert_eq!(
            state.arm(PERSON, WORKSPACE).expect("arm").state,
            NetworkTimingCaptureState::Armed
        );
        assert_eq!(state.arm(PERSON, WORKSPACE), Err(NETWORK_TIMING_BUSY));
        assert_eq!(
            state
                .read("another-person", WORKSPACE, COMMAND)
                .expect("cross-scope read")
                .state,
            NetworkTimingCaptureState::NotObserved
        );
        assert!(
            state
                .begin("another-person", WORKSPACE, COMMAND, TRACE)
                .is_none()
        );
        assert_eq!(
            state.read(PERSON, WORKSPACE, COMMAND).expect("read").state,
            NetworkTimingCaptureState::NotObserved
        );
    }

    #[test]
    fn capture_expires_after_ten_minutes_and_can_then_be_rearmed() {
        let state = NetworkTimingState::default();
        let started = Instant::now();
        state
            .arm_at(PERSON, WORKSPACE, started)
            .expect("arm at stable time");
        let recorder = state
            .begin_at(
                PERSON,
                WORKSPACE,
                COMMAND,
                TRACE,
                started + Duration::from_secs(1),
            )
            .expect("begin before expiry");
        assert_eq!(
            state
                .read_at(PERSON, WORKSPACE, COMMAND, started + NETWORK_TIMING_TTL,)
                .expect("expired read")
                .state,
            NetworkTimingCaptureState::NotObserved
        );
        drop(recorder);
        {
            let slot = state.capture.lock().expect("capture lock");
            let capture = slot.as_ref().expect("expired capture");
            assert_eq!(capture.state, NetworkTimingCaptureState::Expired);
            assert!(capture.command_id.is_none());
            assert!(capture.trace_id.is_none());
            assert!(capture.stages.is_empty());
        }
        assert_eq!(
            state
                .arm_at(PERSON, WORKSPACE, started + NETWORK_TIMING_TTL,)
                .expect("rearm")
                .state,
            NetworkTimingCaptureState::Armed
        );
    }

    #[test]
    fn stage_capacity_is_bounded_without_affecting_the_observed_operation() {
        let state = NetworkTimingState::default();
        state.arm(PERSON, WORKSPACE).expect("arm");
        let recorder = state
            .begin(PERSON, WORKSPACE, COMMAND, TRACE)
            .expect("recorder");
        for _ in 0..(NETWORK_TIMING_MAX_STAGE_RECORDS + 1) {
            assert_eq!(
                recorder.observe(NetworkTimingStage::Recovery, || Ok(7)),
                Ok(7)
            );
        }
        drop(recorder);
        let snapshot = state.read(PERSON, WORKSPACE, COMMAND).expect("read");
        assert_eq!(snapshot.state, NetworkTimingCaptureState::Failed);
        assert_eq!(snapshot.error_code, Some(NETWORK_TIMING_CAPACITY));
        assert_eq!(snapshot.stages.len(), NETWORK_TIMING_MAX_STAGE_RECORDS);
    }

    #[test]
    fn collection_contention_never_changes_the_operation_or_claims_completion() {
        let state = NetworkTimingState::default();
        state.arm(PERSON, WORKSPACE).expect("arm");
        let mut recorder = state
            .begin(PERSON, WORKSPACE, COMMAND, TRACE)
            .expect("recorder");
        let slot = state.capture.lock().expect("hold diagnostic lock");
        assert_eq!(
            recorder.observe(NetworkTimingStage::Recovery, || Ok(11)),
            Ok(11)
        );
        drop(slot);
        recorder.complete();

        let snapshot = state.read(PERSON, WORKSPACE, COMMAND).expect("read");
        assert_eq!(snapshot.state, NetworkTimingCaptureState::Failed);
        assert_eq!(snapshot.error_code, Some(NETWORK_TIMING_UNAVAILABLE));
        assert!(snapshot.stages.is_empty());
    }

    #[test]
    fn unknown_failure_code_is_redacted_without_changing_the_returned_error() {
        let state = NetworkTimingState::default();
        state.arm(PERSON, WORKSPACE).expect("arm");
        let mut recorder = state
            .begin(PERSON, WORKSPACE, COMMAND, TRACE)
            .expect("recorder");
        let secret = "password=hunter2";
        assert_eq!(
            recorder.observe(NetworkTimingStage::Recovery, || Err::<(), _>(secret)),
            Err(secret)
        );
        recorder.fail(secret);
        let snapshot = state.read(PERSON, WORKSPACE, COMMAND).expect("read");
        assert_eq!(snapshot.error_code, Some(NETWORK_TIMING_STAGE_FAILED));
        let serialized = serde_json::to_string(&snapshot).expect("serialize");
        assert!(!serialized.contains("hunter2"));
        assert!(!serialized.contains("password"));
        assert!(!serialized.contains(PERSON));
        assert!(!serialized.contains(WORKSPACE));
    }

    #[test]
    fn timing_command_id_uses_the_public_schema_alphabet() {
        let longest = "x".repeat(128);
        for accepted in ["a", "_next", "A0._:-z", longest.as_str()] {
            assert!(valid_network_timing_command_id(accepted), "{accepted}");
        }
        for rejected in [
            "",
            ".first",
            "-first",
            "contains space",
            "nonascii-\u{5bc6}",
        ] {
            assert!(!valid_network_timing_command_id(rejected), "{rejected}");
        }
        assert!(!valid_network_timing_command_id(&"x".repeat(129)));
    }
}
