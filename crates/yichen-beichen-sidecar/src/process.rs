use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::time::Duration;

use yichen_managed_sidecar::{
    MANAGED_SIDECAR_BOOTSTRAP_CONTROL_CONTRACT, ManagedSidecarBootstrapControlAck,
    ManagedSidecarConfig, ManagedSidecarError, ManagedSidecarErrorKind, ManagedSidecarHealth,
    ManagedSidecarHealthSnapshot, ManagedSidecarMaintenanceOutcome, ManagedSidecarManager,
    ManagedSidecarProfile, ManagedSidecarReadiness, ManagedSidecarStartOutcome,
    ManagedSidecarStopOutcome, ManagedSidecarStreamEvent, ManagedSidecarSupervisionPolicy,
    ManagedSidecarSupervisionSnapshot,
};
use yichen_runtime::{ManagedProcessId, ManagedProcessSnapshot, ProcessSupervisorPort, StopReason};

pub const BEICHEN_PROCESS_ID: &str = "beichen.sidecar";
pub const BEICHEN_SESSION_TOKEN_ENVIRONMENT: &str = "YICHEN_SIDECAR_SESSION_TOKEN";
pub const BEICHEN_BOOTSTRAP_PROTOCOL: &str = "beichen-sidecar-bootstrap.v2";
pub const BEICHEN_BOOTSTRAP_CONTRACT: &str = MANAGED_SIDECAR_BOOTSTRAP_CONTROL_CONTRACT;
pub const BEICHEN_BOOTSTRAP_CONTROL_CONTRACT: &str = MANAGED_SIDECAR_BOOTSTRAP_CONTROL_CONTRACT;
pub const BEICHEN_SUPERVISED_BOOTSTRAP_CONTRACT: &str = "beichen.supervised.v1";

pub type BeichenSidecarError = ManagedSidecarError;
pub type BeichenSidecarErrorKind = ManagedSidecarErrorKind;
pub type BeichenSidecarHealth = ManagedSidecarHealth;
pub type BeichenMaintenanceOutcome = ManagedSidecarMaintenanceOutcome;
pub type BeichenStartOutcome = ManagedSidecarStartOutcome;
pub type BeichenStopOutcome = ManagedSidecarStopOutcome;
pub type BeichenStreamEvent = ManagedSidecarStreamEvent;
pub type BeichenBootstrapControlAck = ManagedSidecarBootstrapControlAck;
pub type BeichenHealthSnapshot = ManagedSidecarHealthSnapshot;
pub type BeichenReadiness = ManagedSidecarReadiness;
pub type BeichenSupervisionSnapshot = ManagedSidecarSupervisionSnapshot;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BeichenSidecarConfig(ManagedSidecarConfig);

impl BeichenSidecarConfig {
    pub fn new(
        executable: impl Into<PathBuf>,
        resource_root: impl Into<PathBuf>,
        data_root: impl Into<PathBuf>,
    ) -> Result<Self, BeichenSidecarError> {
        let supervision_policy = ManagedSidecarSupervisionPolicy::new(
            Duration::from_secs(60),
            Duration::from_secs(8),
            Duration::from_secs(60),
            Duration::from_secs(5),
            3,
            Duration::from_secs(180),
            Duration::from_secs(30),
            Duration::from_secs(30),
        )?;
        let profile = ManagedSidecarProfile::new(
            BEICHEN_PROCESS_ID,
            BEICHEN_SESSION_TOKEN_ENVIRONMENT,
            BEICHEN_BOOTSTRAP_PROTOCOL,
            "beichen",
        )?
        .with_supervised_bootstrap(BEICHEN_SUPERVISED_BOOTSTRAP_CONTRACT, supervision_policy)?;
        ManagedSidecarConfig::new(profile, executable, resource_root, data_root).map(Self)
    }

    pub fn new_repair(
        executable: impl Into<PathBuf>,
        resource_root: impl Into<PathBuf>,
        repair_data_root: impl Into<PathBuf>,
        incident_id: impl Into<String>,
    ) -> Result<Self, BeichenSidecarError> {
        let incident_id = incident_id.into();
        if !valid_bootstrap_id(&incident_id) {
            return Err(ManagedSidecarError::invalid_startup_argument());
        }
        let config = Self::new(executable, resource_root, repair_data_root)?
            .0
            .with_startup_option("--worker-mode", "repair")?
            .with_startup_option("--incident-id", incident_id)?;
        Ok(Self(config))
    }

    /// Fixed by the desktop at process startup; never re-read pending dependency state.
    pub fn with_dependency_snapshot(self, snapshot: &str) -> Result<Self, BeichenSidecarError> {
        if snapshot.is_empty() || snapshot.len() > 16 * 1024 || snapshot.contains('\0') {
            return Err(ManagedSidecarError::invalid_startup_argument());
        }
        self.0.with_startup_option("--dependency-snapshot", snapshot).map(Self)
    }

    #[must_use]
    pub fn executable(&self) -> &Path {
        self.0.executable()
    }

    #[must_use]
    pub fn resource_root(&self) -> &Path {
        self.0.resource_root()
    }

    #[must_use]
    pub fn data_root(&self) -> &Path {
        self.0.data_root()
    }
}

fn valid_bootstrap_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

pub struct BeichenSidecarManager(ManagedSidecarManager);

impl BeichenSidecarManager {
    pub fn new(config: BeichenSidecarConfig) -> Result<Self, BeichenSidecarError> {
        ManagedSidecarManager::new(config.0).map(Self)
    }

    #[must_use]
    pub fn snapshot(&self) -> &ManagedProcessSnapshot {
        self.0.snapshot()
    }

    pub fn start(&mut self) -> Result<BeichenStartOutcome, BeichenSidecarError> {
        self.0.start()
    }

    pub fn health(&mut self) -> Result<BeichenSidecarHealth, BeichenSidecarError> {
        self.0.health()
    }

    pub fn begin_load(
        &mut self,
        data_generation: impl Into<String>,
        receipt_sha256: impl Into<String>,
    ) -> Result<BeichenBootstrapControlAck, BeichenSidecarError> {
        self.0
            .begin_supervised_load(data_generation, receipt_sha256)
    }

    pub fn begin_load_with_native_conversation_reset(
        &mut self,
        data_generation: impl Into<String>,
        receipt_sha256: impl Into<String>,
        owner_id: &str,
    ) -> Result<BeichenBootstrapControlAck, BeichenSidecarError> {
        self.0.begin_supervised_load_with_native_conversation_reset(
            data_generation,
            receipt_sha256,
            Some(owner_id),
        )
    }

    pub fn grant_effects(
        &mut self,
        receipt_sha256: impl Into<String>,
    ) -> Result<BeichenBootstrapControlAck, BeichenSidecarError> {
        self.0.grant_supervised_effects(receipt_sha256)
    }

    pub fn cancel_loading(
        &mut self,
        reason_code: impl Into<String>,
    ) -> Result<BeichenBootstrapControlAck, BeichenSidecarError> {
        self.0.cancel_supervised_loading(reason_code)
    }

    pub fn stop_with_timeout(
        &mut self,
        reason: StopReason,
        timeout: Duration,
    ) -> Result<BeichenStopOutcome, BeichenSidecarError> {
        self.0.stop_with_timeout(reason, timeout)
    }

    pub fn repair_channel_control(
        &mut self,
        payload: serde_json::Value,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<serde_json::Value, BeichenSidecarError> {
        self.0.execute_repair_channel_control(payload, cancelled)
    }

    #[must_use]
    pub const fn readiness(&self) -> BeichenReadiness {
        self.0.readiness()
    }

    #[must_use]
    pub fn health_snapshot(&self) -> Option<&BeichenHealthSnapshot> {
        self.0.last_health_snapshot()
    }

    #[must_use]
    pub fn supervision_snapshot(&self) -> BeichenSupervisionSnapshot {
        self.0.supervision_snapshot()
    }

    #[must_use]
    pub const fn worker_generation(&self) -> u64 {
        self.0.worker_generation()
    }
}

impl Deref for BeichenSidecarManager {
    type Target = ManagedSidecarManager;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for BeichenSidecarManager {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl ProcessSupervisorPort for BeichenSidecarManager {
    type Error = BeichenSidecarError;

    fn request_start(&mut self, process_id: &ManagedProcessId) -> Result<(), Self::Error> {
        self.0.request_start(process_id)
    }

    fn request_stop(
        &mut self,
        process_id: &ManagedProcessId,
        reason: StopReason,
    ) -> Result<(), Self::Error> {
        self.0.request_stop(process_id, reason)
    }

    fn snapshot(
        &self,
        process_id: &ManagedProcessId,
    ) -> Result<ManagedProcessSnapshot, Self::Error> {
        ProcessSupervisorPort::snapshot(&self.0, process_id)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use yichen_runtime::ProcessPhase;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-beichen-sidecar-wrapper-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create test root");
            Self(path.canonicalize().expect("canonical test root"))
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove test root");
        }
    }

    #[test]
    fn compatibility_wrapper_uses_the_beichen_profile() {
        let root = TestRoot::new();
        let runtime = root.0.join("runtime");
        let resources = runtime.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let executable = runtime.join("beichen-sidecar.exe");
        fs::write(&executable, b"fixture").expect("executable fixture");
        let config =
            BeichenSidecarConfig::new(executable, resources, root.0.join("data")).expect("config");
        let manager = BeichenSidecarManager::new(config).expect("manager");

        assert_eq!(manager.snapshot().process_id.as_str(), BEICHEN_PROCESS_ID);
        assert_eq!(manager.snapshot().phase, ProcessPhase::Stopped);
        assert!(manager.snapshot().validate().is_ok());
    }

    #[test]
    fn dependency_snapshot_is_bounded_and_cannot_be_replaced_in_one_launch() {
        let root = TestRoot::new();
        let resources = root.0.join("runtime/_internal");
        fs::create_dir_all(&resources).unwrap();
        let executable = root.0.join("runtime/beichen-sidecar.exe");
        fs::write(&executable, b"fixture").unwrap();
        let config = BeichenSidecarConfig::new(executable, resources, root.0.join("data")).unwrap();
        for invalid in ["".to_owned(), "x".repeat(16 * 1024 + 1), "bad\0value".to_owned()] {
            assert!(config.clone().with_dependency_snapshot(&invalid).is_err());
        }
        let selected = config.with_dependency_snapshot(r#"{"schema_version":1,"cpu":null,"gpu":null}"#).unwrap();
        assert!(selected.with_dependency_snapshot("{}").is_err());
    }
}
