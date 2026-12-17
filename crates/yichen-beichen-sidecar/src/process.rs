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

    /// Read-only assets for normal workers; the installed bank may be absent.
    ///
    /// Resource nesting is allowed, but data and permit roots must remain separate.
    /// The stored path must be UTF-8 for lossless startup-option inspection.
    pub fn with_model_asset_root(self, assets: &Path) -> Result<Self, BeichenSidecarError> {
        if self.0.startup_option_value("--worker-mode") == Some("repair") {
            return Err(ManagedSidecarError::invalid_startup_argument());
        }
        let assets = normalize_model_asset_root(assets)?;
        if model_asset_roots_overlap(&assets, self.data_root())? {
            return Err(ManagedSidecarError::invalid_startup_argument());
        }
        if let Some(permits) = self.0.startup_option_value("--channel-permit-root") {
            if model_asset_roots_overlap(&assets, Path::new(permits))? {
                return Err(ManagedSidecarError::invalid_startup_argument());
            }
        }
        self.0.with_startup_option("--model-asset-root", assets.into_os_string()).map(Self)
    }

    /// Keep physical permits stable without moving Beichen's catalog.
    ///
    /// UTF-8 is required so later model-root checks can inspect this option.
    pub fn with_channel_permit_root(self, permits: &Path) -> Result<Self, BeichenSidecarError> {
        if permits.to_str().is_none()
            || !permits.is_absolute()
            || permits.components().any(|part| matches!(part, std::path::Component::ParentDir | std::path::Component::CurDir))
            || permits.starts_with(self.data_root()) || self.data_root().starts_with(permits)
            || permits.starts_with(self.resource_root()) || self.resource_root().starts_with(permits)
        {
            return Err(ManagedSidecarError::invalid_startup_argument());
        }
        if let Some(assets) = self.0.startup_option_value("--model-asset-root") {
            if model_asset_roots_overlap(Path::new(assets), permits)? {
                return Err(ManagedSidecarError::invalid_startup_argument());
            }
        }
        self.0.with_startup_option("--channel-permit-root", permits).map(Self)
    }

    /// Normal desktop workers only. It adds no dependency on Workbench startup.
    pub fn with_ocr_runtime_root(self, root: &Path) -> Result<Self, BeichenSidecarError> {
        if self.0.startup_option_value("--worker-mode") == Some("repair") || !root.is_dir() {
            return Err(ManagedSidecarError::invalid_startup_argument());
        }
        let root = normalize_model_asset_root(root)?;
        if model_asset_roots_overlap(&root, self.data_root())? {
            return Err(ManagedSidecarError::invalid_startup_argument());
        }
        self.0.with_startup_option("--ocr-runtime-root", root.into_os_string()).map(Self)
    }

    /// Only the sibling conversation owner's fixed catalog and its private Skill input area.
    pub fn with_project_skill_catalog(self, root: &Path) -> Result<Self, BeichenSidecarError> {
        if self.0.startup_option_value("--worker-mode") == Some("repair")
            || !root.is_absolute() || root.file_name().and_then(|name| name.to_str()) != Some("conversation_framework")
            || root.components().any(|part| matches!(part, std::path::Component::ParentDir | std::path::Component::CurDir))
            || root.starts_with(self.data_root()) || self.data_root().starts_with(root)
            || root.starts_with(self.resource_root()) || self.resource_root().starts_with(root)
        {
            return Err(ManagedSidecarError::invalid_startup_argument());
        }
        self.0.with_startup_option("--project-skill-catalog", root).map(Self)
    }

    /// Normal desktop workers only. It adds no dependency on Workbench startup.
    pub fn with_external_sequence_port(self) -> Result<Self, BeichenSidecarError> {
        self.0.with_external_sequence_control().map(Self)
    }

    pub fn with_workbench_furnace_port(self) -> Result<Self, BeichenSidecarError> {
        self.0.with_furnace_control().map(Self)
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

fn normalize_model_asset_root(root: &Path) -> Result<PathBuf, BeichenSidecarError> {
    // Components can erase embedded "." (notably on Windows); inspect spelling first.
    let spelling = root.as_os_str().to_string_lossy();
    if !root.is_absolute()
        || spelling.contains('\0')
        || spelling.split(['/', '\\']).any(|part| matches!(part, "." | ".."))
    {
        return Err(ManagedSidecarError::invalid_startup_argument());
    }
    // Screen root-first before canonicalize can follow any ancestor link.
    for ancestor in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let metadata = match std::fs::symlink_metadata(ancestor) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
                && ancestor == root
                && root.file_name().is_some_and(|name| name == yichen_runtime::BUILTIN_MODEL_DIRECTORY) =>
                break,
            Err(_) => return Err(ManagedSidecarError::invalid_startup_argument()),
        };
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(ManagedSidecarError::invalid_startup_argument());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            // FILE_ATTRIBUTE_REPARSE_POINT also covers junctions.
            if metadata.file_attributes() & 0x400 != 0 {
                return Err(ManagedSidecarError::invalid_startup_argument());
            }
        }
    }
    let resolved = model_asset_comparison_path(root)?;
    if resolved.to_str().is_none() {
        return Err(ManagedSidecarError::invalid_startup_argument());
    }
    Ok(resolved)
}

fn model_asset_roots_overlap(model: &Path, other: &Path) -> Result<bool, BeichenSidecarError> {
    let model = model_asset_comparison_path(model)?;
    let other = model_asset_comparison_path(other)?;
    Ok(model.starts_with(&other) || other.starts_with(&model))
}

// Match native canonical prefixes (including Windows verbatim/case normalization).
// Data and permit roots may be deferred, so preserve only genuinely missing suffixes.
fn model_asset_comparison_path(path: &Path) -> Result<PathBuf, BeichenSidecarError> {
    if !path.is_absolute() {
        return Err(ManagedSidecarError::invalid_startup_argument());
    }
    let mut current = path;
    let mut suffix = Vec::new();
    loop {
        match current.canonicalize() {
            Ok(mut resolved) => {
                for part in suffix.into_iter().rev() {
                    resolved.push(part);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // A dangling link is not an absent directory.
                if !matches!(
                    std::fs::symlink_metadata(current),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound
                ) {
                    return Err(ManagedSidecarError::invalid_startup_argument());
                }
                suffix.push(
                    current.file_name()
                        .ok_or_else(ManagedSidecarError::invalid_startup_argument)?
                        .to_os_string(),
                );
                current = current.parent()
                    .ok_or_else(ManagedSidecarError::invalid_startup_argument)?;
            }
            Err(_) => return Err(ManagedSidecarError::invalid_startup_argument()),
        }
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

    pub fn begin_load_with_native_owner(
        &mut self,
        data_generation: impl Into<String>,
        receipt_sha256: impl Into<String>,
        owner_id: &str,
        reset_native_conversations: bool,
    ) -> Result<BeichenBootstrapControlAck, BeichenSidecarError> {
        self.0.begin_supervised_load_with_native_owner(
            data_generation, receipt_sha256, owner_id, reset_native_conversations,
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

    fn model_config(root: &TestRoot) -> BeichenSidecarConfig {
        let runtime = root.0.join("runtime");
        let resources = runtime.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let executable = runtime.join("beichen-sidecar.exe");
        fs::write(&executable, b"fixture").expect("executable fixture");
        BeichenSidecarConfig::new(executable, resources, root.0.join("data")).expect("config")
    }

    // Append to OsString: PathBuf::push can normalize dots in Windows verbatim paths.
    fn raw_model_path(root: &Path, suffix: &str) -> PathBuf {
        let mut path = root.as_os_str().to_os_string();
        path.push(std::path::MAIN_SEPARATOR_STR);
        path.push(suffix);
        PathBuf::from(path)
    }

    #[test]
    fn model_asset_argument_is_readable_and_resource_nesting_is_allowed() {
        let root = TestRoot::new();
        let config = model_config(&root);
        let models = root.0.join("models");
        fs::create_dir(&models).expect("models");
        let selected = config.clone().with_model_asset_root(&models).expect("model config");
        let canonical = models.canonicalize().expect("canonical models");
        assert_eq!(
            selected.0.startup_option_value("--model-asset-root"),
            Some(canonical.to_str().expect("UTF-8 fixture"))
        );
        let nested = config.resource_root().join("models");
        fs::create_dir(&nested).expect("nested models");
        assert!(config.clone().with_model_asset_root(&nested).is_ok());
        assert!(config.clone().with_model_asset_root(config.resource_root()).is_ok());
        assert!(config.with_model_asset_root(&root.0.join("runtime")).is_ok());
    }

    #[test]
    fn model_asset_root_rejects_missing_file_relative_nul_and_traversal() {
        let root = TestRoot::new();
        let config = model_config(&root);
        fs::create_dir_all(root.0.join("models/child")).expect("models");
        let file = root.0.join("file");
        fs::write(&file, b"fixture").expect("file");
        let separator = std::path::MAIN_SEPARATOR;
        for invalid in [
            root.0.join("missing-models"),
            file.clone(),
            file.join("missing-models"),
            PathBuf::from("models"),
            raw_model_path(&root.0, "models\0bad"),
            raw_model_path(&root.0, &format!("models{separator}.{separator}child")),
            raw_model_path(&root.0, &format!("models{separator}..{separator}models")),
        ] {
            assert!(config.clone().with_model_asset_root(&invalid).is_err());
        }
    }

    #[test]
    fn model_asset_root_rejects_data_overlap_in_both_directions() {
        let root = TestRoot::new();
        let config = model_config(&root);
        let data = config.data_root().to_path_buf();
        fs::create_dir_all(data.join("models")).expect("data");
        for invalid in [data.clone(), data.join("models"), root.0.clone()] {
            assert!(config.clone().with_model_asset_root(&invalid).is_err());
        }
        let models = root.0.join("models");
        fs::create_dir(&models).expect("models");
        let deferred = BeichenSidecarConfig::new(
            config.executable(),
            config.resource_root(),
            models.join("future-data"),
        ).expect("deferred config");
        assert!(deferred.with_model_asset_root(&models).is_err());
    }

    #[test]
    fn model_and_permit_overlap_is_rejected_in_either_option_order() {
        let root = TestRoot::new();
        let config = model_config(&root);
        let models = root.0.join("assets/models");
        fs::create_dir_all(&models).expect("models");
        for permits in [
            models.clone(),
            root.0.join("assets"),
            models.join("future-permits"),
        ] {
            let with_permits = config.clone().with_channel_permit_root(&permits)
                .expect("independent permits");
            assert!(with_permits.with_model_asset_root(&models).is_err());
            let with_models = config.clone().with_model_asset_root(&models).expect("models");
            assert!(with_models.with_channel_permit_root(&permits).is_err());
        }
        let permits = root.0.join("separate-permits");
        assert!(config.clone().with_channel_permit_root(&permits).expect("permits")
            .with_model_asset_root(&models).is_ok());
        assert!(config.with_model_asset_root(&models).expect("models")
            .with_channel_permit_root(&permits).is_ok());
    }

    #[test]
    fn duplicate_model_option_and_repair_workers_are_rejected() {
        let root = TestRoot::new();
        let config = model_config(&root);
        let models = root.0.join("models");
        fs::create_dir(&models).expect("models");
        let selected = config.clone().with_model_asset_root(&models).expect("models");
        assert!(selected.with_model_asset_root(&models).is_err());
        let repair = BeichenSidecarConfig::new_repair(
            config.executable(),
            config.resource_root(),
            root.0.join("repair-data"),
            "incident-1",
        ).expect("repair config");
        assert_eq!(repair.0.startup_option_value("--worker-mode"), Some("repair"));
        assert!(repair.with_model_asset_root(&models).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn model_root_checks_windows_raw_dots_and_normalizes_path_prefixes() {
        let root = TestRoot::new();
        let config = model_config(&root);
        let models = root.0.join("models");
        fs::create_dir_all(models.join("child")).expect("models");
        let text = root.0.to_str().expect("UTF-8 fixture");
        let ordinary = if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            PathBuf::from(format!(r"\\{unc}"))
        } else {
            PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text))
        };
        let malformed = raw_model_path(&ordinary, r"models\.\child");
        assert!(!malformed.components().any(|part| matches!(
            part, std::path::Component::CurDir | std::path::Component::ParentDir
        )));
        assert!(config.clone().with_model_asset_root(&malformed).is_err());
        let permits = ordinary.join("models");
        let with_permits = config.clone().with_channel_permit_root(&permits).expect("permits");
        assert!(with_permits.with_model_asset_root(&models).is_err());
        let with_models = config.with_model_asset_root(&models).expect("models");
        assert!(with_models.with_channel_permit_root(&permits).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_roots_cannot_be_hidden_from_startup_option_inspection() {
        use std::os::unix::ffi::OsStringExt;
        let root = TestRoot::new();
        let config = model_config(&root);
        let mut raw = root.0.as_os_str().to_os_string();
        raw.push(std::ffi::OsString::from_vec(b"/models-\xff".to_vec()));
        let models = PathBuf::from(raw);
        fs::create_dir(&models).expect("models");
        assert!(config.clone().with_model_asset_root(&models).is_err());
        assert!(config.with_channel_permit_root(&models).is_err());
    }

    #[test]
    fn optional_installed_model_bank_keeps_its_path_when_deleted() {
        let root = TestRoot::new();
        let bank = root.0.join(yichen_runtime::BUILTIN_MODEL_DIRECTORY);
        let expected = root.0.canonicalize().unwrap().join(yichen_runtime::BUILTIN_MODEL_DIRECTORY);
        assert_eq!(normalize_model_asset_root(&bank).unwrap(), expected);
        assert!(!bank.exists());
        assert!(model_asset_roots_overlap(&bank, &bank.join("data")).unwrap());
        assert!(normalize_model_asset_root(&root.0.join("missing-parent").join("model-assets")).is_err());
    }
}
