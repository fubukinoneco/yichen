//! Cache-only observation and explicitly requested immutable environment preparation.
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use crate::{MaintenanceResult, dependencies::{DependencyProfile, DependencyReport, DEPENDENCY_CATALOG}, manifest::{PortableRelease, lower_hex, sha256_file}, tree};
use super::{ManagedContext, Lease, read_json, now_ms, safe_name, download::{self, DependencyArtifact, Download}, archive};

pub const LOCK_FILE: &str = "runtime/maintenance/dependencies.json";
const CACHE_FILE: &str = "dependency-check.json";
pub(crate) const SOVITS_FAMILY: &str = "shared-gpu";
const SOVITS_PROGRAM: &str = "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal";
const SOVITS_WORKER: &str = "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/sovits_worker.py";
const PYTHON_TAR_NAME: &str = "cpython-3.10.16+20241219-x86_64-pc-windows-msvc-shared-install_only.tar.gz";
const PYTHON_TAR_SHA256: &str = "10f7221c5eaa1bb78c24aeff00a4a34234ca8ec8ae038c4052acfdd65ab71966";
const PYTHON_TAR_SIZE: u64 = 38_932_005;
const PYTHON_TAR_EXPANDED: u64 = 125_074_130;
const PYTHON_TAR_EXECUTABLE: &str = "python/python.exe";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyLock { pub schema_version: u32, pub platform: String, pub families: Vec<FamilyLock> }

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FamilyLock {
    pub family: String,
    pub admission: String,
    pub blockers: Vec<String>,
    pub supported_program: String,
    pub python_abi: String,
    pub python: Option<PythonLock>,
    pub wheels: Vec<WheelLock>,
    pub installed_size_bytes: Option<u64>,
    pub consumers: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PythonLock { pub archive: Download, pub executable: String, pub expanded_size_bytes: u64, pub license: String }

impl PythonLock {
    fn approved_tar(&self) -> bool {
        self.archive.name == PYTHON_TAR_NAME && self.archive.sha256 == PYTHON_TAR_SHA256
            && self.archive.size_bytes == PYTHON_TAR_SIZE && self.expanded_size_bytes == PYTHON_TAR_EXPANDED
            && self.executable == PYTHON_TAR_EXECUTABLE
            && download::https_url(&self.archive.url).is_ok_and(|url| url.query().is_none() && download::approved_python_url(&url))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WheelLock { pub distribution: String, pub version: String, pub artifact: DependencyArtifact, pub license: String }

impl DependencyLock {
    pub fn validate(&self) -> MaintenanceResult<()> {
        if self.schema_version != 1 || self.platform != "windows-x86_64" || self.families.len() != 2 {
            return Err("maintenance.dependencies.lock_invalid".into());
        }
        let mut families = BTreeSet::new();
        for family in &self.families {
            if !valid_family(&family.family) || !families.insert(&family.family) || family.consumers != ["sovits"]
                || semver::VersionReq::parse(&family.supported_program).is_err() || family.python_abi != "cp310"
                || family.blockers.len() > 32 || family.blockers.iter().any(|b| b.is_empty() || b.len() > 200) {
                return Err("maintenance.dependencies.lock_invalid".into());
            }
            match family.admission.as_str() {
                "blocked" if !family.blockers.is_empty() && family.python.is_none() && family.wheels.is_empty()
                    && family.installed_size_bytes.is_none() => continue,
                "admitted" if family.blockers.is_empty() => {},
                _ => return Err("maintenance.dependencies.lock_invalid".into()),
            }
            let python = family.python.as_ref().ok_or("maintenance.dependencies.python_not_locked")?;
            python.archive.validate()?;
            if !(python.archive.name.ends_with(".zip") || python.approved_tar()) || !archive::relative_path(&python.executable)
                || !python.executable.ends_with("python.exe") || python.expanded_size_bytes == 0 || python.license.is_empty()
                || family.wheels.is_empty() || family.wheels.len() > 256
                || family.installed_size_bytes.is_none_or(|n| n == 0 || n > 128 * 1024 * 1024 * 1024) {
                return Err("maintenance.dependencies.lock_invalid".into());
            }
            let mut distributions = BTreeSet::new();
            let mut wheels = BTreeSet::new();
            let mut github_ids = BTreeSet::new();
            for wheel in &family.wheels {
                wheel.artifact.validate()?;
                let distribution = wheel.distribution.to_lowercase().replace('_', "-");
                if let DependencyArtifact::Github(artifact) = &wheel.artifact {
                    if artifact.distribution() != Some((distribution.as_str(), wheel.version.as_str()))
                        || !github_ids.insert(artifact.github_asset_id) {
                        return Err("maintenance.dependencies.wheel_lock_invalid".into());
                    }
                }
                if !safe_name(&wheel.distribution) || !wheel.distribution.as_bytes()[0].is_ascii_alphanumeric()
                    || wheel.distribution.len() > 128 || wheel.distribution.contains('+')
                    || !safe_name(&wheel.version) || !wheel.version.as_bytes()[0].is_ascii_digit() || wheel.version.len() > 128 || wheel.license.is_empty()
                    || !distributions.insert(distribution)
                    || !wheels.insert(wheel.artifact.name().to_ascii_lowercase()) || !wheel.artifact.name().ends_with(".whl") {
                    return Err("maintenance.dependencies.wheel_lock_invalid".into());
                }
            }
            // Do not admit new GPU consumers or duplicate ONNX import spaces by installing packages.
            let torch = family.wheels.iter().find(|w| w.distribution == "torch");
            let torchaudio = family.wheels.iter().find(|w| w.distribution == "torchaudio");
            if distributions.contains("onnxruntime-gpu") || distributions.contains("torchvision")
                || !torch.zip(torchaudio).is_some_and(|(torch, audio)| torch.version == audio.version &&
                    if family.family == SOVITS_FAMILY {
                        torch.version.strip_prefix("2.10.0+cu").is_some_and(|cuda| !cuda.is_empty() && cuda.bytes().all(|b| b.is_ascii_digit()))
                    } else { torch.version == "2.10.0+cpu" }) {
                return Err("maintenance.dependencies.consumer_lock_not_admitted".into());
            }
        }
        Ok(())
    }
}

fn valid_family(value: &str) -> bool { matches!(value, "cpu" | "shared-gpu") }

pub(crate) fn update_family(value: &str) -> MaintenanceResult<&'static str> {
    // Keep the old command argument, not an independently installable second SoVITS environment.
    if valid_family(value) { Ok(SOVITS_FAMILY) } else { Err("maintenance.dependencies.family_invalid".into()) }
}

fn lock(context: &ManagedContext) -> MaintenanceResult<(DependencyLock, String)> {
    let bytes = context.sealed_file(LOCK_FILE, 2 * 1024 * 1024)?;
    let lock: DependencyLock = serde_json::from_slice(&bytes).map_err(|_| "maintenance.dependencies.lock_invalid")?;
    lock.validate()?;
    Ok((lock, format!("{:x}", Sha256::digest(bytes))))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentSnapshot {
    pub env_id: String,
    pub family: String,
    pub lock_sha256: String,
    pub python_executable: PathBuf,
    pub site_packages: PathBuf,
    pub python_sha256: String,
    pub supported_program: String,
    pub packages: Vec<PackageVersion>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageVersion { pub distribution: String, pub version: String }

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencySnapshot {
    pub schema_version: u32,
    pub installation_root: PathBuf,
    pub program_build_id: String,
    pub cpu: Option<EnvironmentSnapshot>,
    pub gpu: Option<EnvironmentSnapshot>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FamilyState { schema_version: u32, active: Option<EnvironmentSnapshot>, pending: Option<EnvironmentSnapshot> }

fn state(context: &ManagedContext, family: &str) -> MaintenanceResult<FamilyState> {
    read_state(context, family, false)
}

fn read_state(context: &ManagedContext, family: &str, repair: bool) -> MaintenanceResult<FamilyState> {
    if !valid_family(family) { return Err("maintenance.dependencies.family_invalid".into()); }
    let path = context.state_root.join(format!("deps/{family}.json"));
    if !path.exists() { return Ok(FamilyState { schema_version: 1, ..FamilyState::default() }); }
    let record: FamilyState = read_json(&path, 256 * 1024)?;
    if record.schema_version != 1 { return Err("maintenance.dependencies.state_invalid".into()); }
    for snapshot in record.active.iter().chain(&record.pending) { validate_snapshot(context, family, snapshot, repair)?; }
    Ok(record)
}

fn validate_snapshot(context: &ManagedContext, family: &str, snapshot: &EnvironmentSnapshot, repair: bool) -> MaintenanceResult<()> {
    if snapshot.family != family || !safe_name(&snapshot.env_id) || !lower_hex(&snapshot.lock_sha256, 64)
        || !lower_hex(&snapshot.python_sha256, 64) || snapshot.packages.len() > 256 {
        return Err("maintenance.dependencies.snapshot_invalid".into());
    }
    let root = context.state_root.join("deps/env").join(&snapshot.env_id);
    tree::canonical_root(&root)?;
    if snapshot.python_executable != root.join("Scripts/python.exe") || snapshot.site_packages != root.join("Lib/site-packages") {
        return Err("maintenance.dependencies.snapshot_scope_invalid".into());
    }
    if repair {
        // Missing packages may be reinstalled in a new environment; a reparse
        // point or a malformed receipt must never be treated as missing.
        let library = snapshot.site_packages.parent().ok_or("maintenance.dependencies.snapshot_scope_invalid")?;
        for path in [library, snapshot.site_packages.as_path()] {
            match fs::symlink_metadata(path) {
                Ok(_) => { tree::canonical_root(path)?; },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(_) => return Err("maintenance.dependencies.snapshot_scope_invalid".into()),
            }
        }
    } else {
        tree::canonical_root(&snapshot.site_packages)?;
    }
    tree::canonical_root(snapshot.python_executable.parent().ok_or("maintenance.dependencies.snapshot_scope_invalid")?)?;
    tree::safe_file(&snapshot.python_executable)?;
    let receipt: EnvironmentSnapshot = read_json(&root.join("ready.json"), 256 * 1024)?;
    if serde_json::to_value(&receipt).ok() != serde_json::to_value(snapshot).ok() {
        return Err("maintenance.dependencies.receipt_mismatch".into());
    }
    Ok(())
}

fn compatible(context: &ManagedContext, snapshot: &EnvironmentSnapshot, current_lock_sha256: &str) -> MaintenanceResult<bool> {
    if snapshot.lock_sha256 != current_lock_sha256 { return Ok(false); }
    let version = semver::Version::parse(&context.version).map_err(|_| "maintenance.dependencies.program_version_invalid")?;
    Ok(semver::VersionReq::parse(&snapshot.supported_program).map_err(|_| "maintenance.dependencies.snapshot_invalid")?.matches(&version))
}

fn admitted_snapshot(context: &ManagedContext, snapshot: &EnvironmentSnapshot, family: &FamilyLock, lock_hash: &str) -> MaintenanceResult<bool> {
    if family.admission != "admitted" || !compatible(context, snapshot, lock_hash)? { return Ok(false); }
    if snapshot.supported_program != family.supported_program
        || !snapshot.packages.iter().map(|p| (&p.distribution, &p.version)).eq(family.wheels.iter().map(|w| (&w.distribution, &w.version))) {
        return Err("maintenance.dependencies.snapshot_lock_mismatch".into());
    }
    Ok(true)
}

/// Called once after the host acquires its primary-instance lease. Never from a child launch or settings page.
pub fn startup_snapshot(context: &ManagedContext) -> MaintenanceResult<DependencySnapshot> {
    let mut snapshot = DependencySnapshot { schema_version: 1, installation_root: context.installation_root.clone(),
        program_build_id: context.build_id.clone(), cpu: None, gpu: None };
    if !context.state_root.join("deps").exists() { return Ok(snapshot); }
    let (lock, current_lock_sha256) = lock(context)?;
    let lease = match Lease::acquire(context, "dependencies.lock") {
        Ok(lease) => Some(lease),
        Err(error) if error == "maintenance.managed.operation_busy" => None,
        Err(error) => return Err(error),
    };
    for family_name in [SOVITS_FAMILY, "cpu"] {
        let family = lock.families.iter().find(|f| f.family == family_name).ok_or("maintenance.dependencies.family_invalid")?;
        if family.admission != "admitted" || (family_name == "cpu" && context.resource_root.join(SOVITS_PROGRAM).join("sovits-source.json").is_file()) {
            continue;
        }
        let mut record = state(context, family_name)?;
        let mut promoted = false;
        if let Some(pending) = record.pending.as_ref().filter(|_| lease.is_some()) {
            if admitted_snapshot(context, pending, family, &current_lock_sha256)? {
                if sha256_file(&pending.python_executable)? != pending.python_sha256 {
                    return Err("maintenance.dependencies.python_integrity_failed".into());
                }
                record.active = record.pending.take();
                tree::atomic_write_json(&context.state_root.join(format!("deps/{family_name}.json")), &record)?;
                promoted = true;
            }
        }
        if let Some(active) = record.active {
            if admitted_snapshot(context, &active, family, &current_lock_sha256)? {
                if !promoted && sha256_file(&active.python_executable)? != active.python_sha256 {
                    return Err("maintenance.dependencies.python_integrity_failed".into());
                }
                if family_name == SOVITS_FAMILY { snapshot.gpu = Some(active); } else { snapshot.cpu = Some(active); }
                break;
            }
        }
    }
    Ok(snapshot)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedEnvironmentStatus {
    pub family: String,
    pub state: String,
    pub active_env_id: Option<String>,
    pub pending_env_id: Option<String>,
    pub blockers: Vec<String>,
}

fn statuses(context: &ManagedContext) -> MaintenanceResult<Vec<ManagedEnvironmentStatus>> {
    let (lock, current_lock_sha256) = lock(context)?;
    lock.families.iter().map(|family| {
        let state = state(context, &family.family)?;
        let incompatible = state.active.iter().chain(&state.pending).any(|s| !admitted_snapshot(context, s, family, &current_lock_sha256).unwrap_or(false));
        Ok(ManagedEnvironmentStatus { family: family.family.clone(),
            state: if incompatible { "incompatible" } else if state.pending.is_some() { "restart_required" } else if state.active.is_some() { "prepared_not_inference_verified" }
                else if family.admission == "blocked" { "not_configured" } else { "not_installed" }.into(),
            active_env_id: state.active.map(|s| s.env_id), pending_env_id: state.pending.map(|s| s.env_id), blockers: family.blockers.clone() })
    }).collect()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheSuccess {
    pub checked_at_ms: u64, pub build_id: String, pub catalog_sha256: String,
    pub profile: DependencyProfile, pub scope: String, pub report: DependencyReport,
    pub managed: Vec<ManagedEnvironmentStatus>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheFailure { pub attempted_at_ms: u64, pub code: String }
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CacheRecord { schema_version: u32, last_success: Option<CacheSuccess>, last_error: Option<CacheFailure> }
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyCacheView {
    pub schema_version: u32, pub current_build_id: String, pub current_catalog_sha256: Option<String>,
    pub stale: bool, pub last_success: Option<CacheSuccess>, pub last_error: Option<CacheFailure>,
}

pub fn read_cache(context: &ManagedContext) -> MaintenanceResult<DependencyCacheView> {
    let path = context.state_root.join(CACHE_FILE);
    let record: CacheRecord = if path.exists() { read_json(&path, 4 * 1024 * 1024)? }
        else { CacheRecord { schema_version: 1, ..CacheRecord::default() } };
    if record.schema_version != 1 { return Err("maintenance.dependencies.cache_invalid".into()); }
    let release = PortableRelease::read(&context.resource_root)?;
    let catalog = release.program_files.iter().find(|f| f.path == DEPENDENCY_CATALOG).map(|f| f.sha256.clone());
    Ok(DependencyCacheView { schema_version: 1, current_build_id: context.build_id.clone(),
        stale: record.last_success.as_ref().is_none_or(|s| s.build_id != context.build_id || Some(&s.catalog_sha256) != catalog.as_ref()),
        current_catalog_sha256: catalog, last_success: record.last_success, last_error: record.last_error })
}

pub fn check_all_and_cache(context: &ManagedContext) -> MaintenanceResult<DependencyCacheView> {
    check(context, DependencyProfile::Cpu, true)
}
pub fn check_and_cache(context: &ManagedContext, profile: DependencyProfile) -> MaintenanceResult<DependencyCacheView> {
    check(context, profile, false)
}
fn check(context: &ManagedContext, profile: DependencyProfile, all: bool) -> MaintenanceResult<DependencyCacheView> {
    let _lease = Lease::acquire(context, "check.lock")?;
    let previous = read_cache(context)?;
    let checked = (|| {
        let report = if all { crate::dependencies::inspect_all_dependencies(&context.resource_root)? }
            else { crate::dependencies::inspect_dependencies(&context.resource_root, profile)? };
        let managed = match statuses(context) {
            Ok(status) => status,
            Err(error) if error == "maintenance.managed.control_not_sealed" => vec![ManagedEnvironmentStatus {
                family: "shared-gpu".into(), state: "not_configured".into(), active_env_id: None, pending_env_id: None, blockers: vec![error] }],
            Err(error) => return Err(error),
        };
        Ok(CacheSuccess { checked_at_ms: now_ms(), build_id: context.build_id.clone(),
            catalog_sha256: previous.current_catalog_sha256.clone().ok_or("maintenance.dependencies.catalog_not_sealed")?,
            profile, scope: if all { "all" } else { "profile" }.into(), report, managed })
    })();
    let record = match checked {
        Ok(success) => CacheRecord { schema_version: 1, last_success: Some(success), last_error: None },
        Err(code) => CacheRecord { schema_version: 1, last_success: previous.last_success,
            last_error: Some(CacheFailure { attempted_at_ms: now_ms(), code }) },
    };
    tree::atomic_write_json(&context.state_root.join(CACHE_FILE), &record)?;
    read_cache(context)
}

#[derive(Debug, Serialize)]
pub struct LaunchReceipt { pub started: bool, pub restart_required: bool, pub installation_complete: bool }

pub fn launch_update(context: &ManagedContext, family: &str) -> MaintenanceResult<LaunchReceipt> {
    let family = update_family(family)?;
    let helper = context.resource_root.join("runtime/maintenance/yichen-updater.exe");
    context.sealed_file("runtime/maintenance/yichen-updater.exe", 256 * 1024 * 1024)?;
    let mut command = Command::new(helper);
    command.arg("update-deps").arg(&context.installation_root).arg(family).arg("--interactive")
        .current_dir(&context.installation_root).stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; command.creation_flags(0x0000_0010); }
    command.spawn().map_err(|_| "maintenance.dependencies.launch_failed")?;
    Ok(LaunchReceipt { started: true, restart_required: true, installation_complete: false })
}

fn clean_python(program: &Path) -> Command {
    let mut command = Command::new(program);
    for key in ["PYTHONPATH", "PYTHONHOME", "VIRTUAL_ENV", "CONDA_PREFIX", "PIP_INDEX_URL", "PIP_EXTRA_INDEX_URL", "PIP_TARGET", "PIP_PREFIX"] {
        command.env_remove(key);
    }
    command.env("PYTHONNOUSERSITE", "1").env("PIP_CONFIG_FILE", "nul").stdin(Stdio::null());
    command
}

fn execute(command: &mut Command) -> MaintenanceResult<()> {
    let status = command.status().map_err(|_| "maintenance.dependencies.process_failed")?;
    if !status.success() { return Err("maintenance.dependencies.install_failed_old_environment_preserved".into()); }
    Ok(())
}

fn probe_environment(context: &ManagedContext, snapshot: &EnvironmentSnapshot, base_python: &Path) -> MaintenanceResult<bool> {
    context.sealed_file(SOVITS_WORKER, 1024 * 1024)?;
    let torch_version = &snapshot.packages.iter().find(|p| p.distribution == "torch")
        .ok_or("maintenance.dependencies.consumer_lock_not_admitted")?.version;
    let packages = serde_json::to_string(&snapshot.packages.iter().map(|p| (&p.distribution, &p.version)).collect::<Vec<_>>())
        .map_err(|_| "maintenance.dependencies.snapshot_invalid")?;
    if packages.len() > 16 * 1024 { return Err("maintenance.dependencies.snapshot_invalid".into()); }
    let base_root = base_python.parent().ok_or("maintenance.dependencies.python_binding_mismatch")?;
    let scratch = context.directory("deps/probe")?;
    let runtime = context.resource_root.join(SOVITS_PROGRAM);
    let mut command = Command::new(&snapshot.python_executable);
    command.args(["-I", "-B", "-X", "utf8=1"]).arg(context.resource_root.join(SOVITS_WORKER)).arg(&runtime)
        .arg("--check-dependencies").arg(packages).arg("--managed-python").arg(&snapshot.python_executable)
        .arg("--managed-site-packages").arg(&snapshot.site_packages).arg("--managed-base-root").arg(base_root)
        .arg("--managed-torch-version").arg(torch_version).current_dir(&scratch)
        .env_clear().env("HF_HUB_OFFLINE", "1").env("TRANSFORMERS_OFFLINE", "1").env("HF_DATASETS_OFFLINE", "1")
        .env("CUDA_VISIBLE_DEVICES", "-1").env("NLTK_DATA", runtime.join("nltk_data"))
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "LANG"] {
        if let Some(value) = std::env::var_os(key) { command.env(key, value); }
    }
    for key in ["TEMP", "TMP", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "HF_HOME", "TORCH_HOME", "XDG_CACHE_HOME", "NUMBA_CACHE_DIR", "MPLCONFIGDIR"] {
        command.env(key, &scratch);
    }
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; command.creation_flags(0x0800_0000); }
    let mut child = command.spawn().map_err(|_| "maintenance.dependencies.probe_failed")?;
    let started = Instant::now();
    let error = loop {
        match child.try_wait() {
            Ok(Some(status)) => return match status.code() {
                Some(0) => Ok(true),
                Some(12) => Ok(false),
                Some(13) => Err("maintenance.dependencies.program_resources_invalid".into()),
                _ => Err("maintenance.dependencies.probe_failed".into()),
            },
            Ok(None) if started.elapsed() < Duration::from_secs(45) => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => break "maintenance.dependencies.probe_timeout",
            Err(_) => break "maintenance.dependencies.probe_failed",
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    Err(error.into())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PythonReceipt { root_name: String, archive_sha256: String, python_sha256: String }

fn indexed_base(context: &ManagedContext, python: &PythonLock, index: &Path) -> MaintenanceResult<Option<PathBuf>> {
    match fs::symlink_metadata(index) {
        Ok(_) => {},
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("maintenance.path_unavailable".into()),
    }
    let receipt: PythonReceipt = read_json(index, 16 * 1024)?;
    if !safe_name(&receipt.root_name) || receipt.archive_sha256 != python.archive.sha256 || !lower_hex(&receipt.python_sha256, 64) {
        return Err("maintenance.dependencies.python_binding_mismatch".into());
    }
    let base = context.state_root.join("deps/py").join(&receipt.root_name);
    tree::canonical_root(&base)?;
    let executable = base.join(&python.executable);
    tree::canonical_root(executable.parent().ok_or("maintenance.dependencies.python_binding_mismatch")?)?;
    tree::safe_file(&executable)?;
    if sha256_file(&executable)? != receipt.python_sha256 { return Err("maintenance.dependencies.python_integrity_failed".into()); }
    Ok(Some(executable))
}

fn prepare_base(context: &ManagedContext, python: &PythonLock, index: &Path, archive_path: &Path) -> MaintenanceResult<PathBuf> {
    // An interrupted extraction has its own final path. Retrying never empties or moves a possibly referenced base.
    let root_name = format!("p-{}-{}", &python.archive.sha256[..12], &crate::new_session_id()[..12]);
    let base = context.directory(&format!("deps/py/{root_name}"))?;
    if python.archive.name.ends_with(".zip") {
        archive::extract_zip(archive_path, &base, python.expanded_size_bytes, &python.archive.sha256)?;
    } else if python.approved_tar() {
        archive::extract_python_tar(archive_path, &base, python.expanded_size_bytes, &python.archive.sha256, &python.executable)?;
    } else {
        return Err("maintenance.dependencies.lock_invalid".into());
    }
    let executable = base.join(&python.executable);
    tree::safe_file(&executable)?;
    let receipt = PythonReceipt { root_name, archive_sha256: python.archive.sha256.clone(), python_sha256: sha256_file(&executable)? };
    tree::atomic_write_json(index, &receipt)?;
    Ok(executable)
}

/// Only the independent helper calls this function after explicit user selection.
pub fn prepare(context: &ManagedContext, selected: &str) -> MaintenanceResult<EnvironmentSnapshot> {
    prepare_with_download(context, selected, |downloads| download::obtain_many(context, downloads, &download::client()?),
        |snapshot, base_python| probe_environment(context, snapshot, base_python))
}

fn prepare_with_download(
    context: &ManagedContext, selected: &str,
    obtain: impl FnOnce(&[DependencyArtifact]) -> MaintenanceResult<Vec<PathBuf>>,
    mut verify: impl FnMut(&EnvironmentSnapshot, &Path) -> MaintenanceResult<bool>,
) -> MaintenanceResult<EnvironmentSnapshot> {
    let selected = update_family(selected)?;
    let (lock, lock_hash) = lock(context)?;
    let family = lock.families.iter().find(|f| f.family == selected).ok_or("maintenance.dependencies.family_invalid")?;
    if family.admission != "admitted" { return Err("maintenance.dependencies.release_lock_not_admitted".into()); }
    let version = semver::Version::parse(&context.version).map_err(|_| "maintenance.dependencies.program_version_invalid")?;
    if !semver::VersionReq::parse(&family.supported_program).map_err(|_| "maintenance.dependencies.lock_invalid")?.matches(&version) {
        return Err("maintenance.dependencies.program_incompatible".into());
    }
    let python = family.python.as_ref().ok_or("maintenance.dependencies.python_not_locked")?;
    let _lease = Lease::acquire(context, "dependencies.lock")?;
    let mut state = read_state(context, selected, true)?;
    let index = context.state_root.join("deps/py/index").join(format!("{}.json", python.archive.sha256));
    let mut verified_base = None;
    for existing in state.pending.iter().chain(&state.active) {
        if admitted_snapshot(context, existing, family, &lock_hash)? {
            if sha256_file(&existing.python_executable)? != existing.python_sha256 {
                return Err("maintenance.dependencies.python_integrity_failed".into());
            }
            let base = indexed_base(context, python, &index)?.ok_or("maintenance.dependencies.python_binding_mismatch")?;
            if existing.site_packages.is_dir() && verify(existing, &base)? { return Ok(existing.clone()); }
            // Keep both old directories/records until an independently prepared environment passes.
            verified_base = Some(base);
            break;
        }
    }

    let base_python = match verified_base { Some(base) => Some(base), None => indexed_base(context, python, &index)? };
    let mut downloads = Vec::with_capacity(family.wheels.len() + 1);
    if base_python.is_none() { downloads.push(DependencyArtifact::Vendor(python.archive.clone())); }
    downloads.extend(family.wheels.iter().map(|wheel| wheel.artifact.clone()));
    let bytes = downloads.iter().try_fold(0u64, |total, artifact| total.checked_add(artifact.size_bytes()))
        .and_then(|n| n.checked_mul(2))
        .and_then(|n| n.checked_add(if base_python.is_none() { python.expanded_size_bytes } else { 0 }))
        .and_then(|n| n.checked_add(family.installed_size_bytes.unwrap_or(0))).ok_or("maintenance.dependencies.size_overflow")?;
    archive::require_space(&context.state_root, bytes)?;
    let cached = obtain(&downloads)?;
    if cached.len() != downloads.len() { return Err("maintenance.dependencies.download_batch_invalid".into()); }
    let (base_python, wheel_paths) = match base_python {
        Some(executable) => (executable, &cached[..]),
        None => {
            context.directory("deps/py/index")?;
            (prepare_base(context, python, &index, &cached[0])?, &cached[1..])
        },
    };
    let env_id = format!("g-{}-{}", &lock_hash[..12], &crate::new_session_id()[..12]);
    let environment = context.directory(&format!("deps/env/{env_id}"))?;
    let wheels_root = context.directory(&format!("deps/work/{env_id}"))?;
    let mut requirements = String::new();
    for (wheel, cached) in family.wheels.iter().zip(wheel_paths) {
        fs::copy(cached, wheels_root.join(wheel.artifact.name())).map_err(|_| "maintenance.dependencies.wheel_copy_failed")?;
        requirements.push_str(&format!("{}=={} --hash=sha256:{}\n", wheel.distribution, wheel.version, wheel.artifact.sha256()));
    }
    let requirements_path = wheels_root.join("requirements.txt");
    fs::write(&requirements_path, requirements).map_err(|_| "maintenance.dependencies.lock_write_failed")?;
    // The base and venv are created in their final paths; neither is moved after creation.
    execute(clean_python(&base_python).args(["-I", "-m", "venv", "--copies"]).arg(&environment))?;
    let executable = environment.join("Scripts/python.exe");
    execute(clean_python(&executable).args(["-I", "-m", "pip", "--isolated", "--disable-pip-version-check", "install", "--no-index",
        "--no-cache-dir", "--require-hashes", "--only-binary=:all:", "--find-links"]).arg(&wheels_root).arg("-r").arg(&requirements_path))?;
    execute(clean_python(&executable).args(["-I", "-m", "pip", "--isolated", "check"]))?;
    // The runtime probe owns the exact ABI, sys.path and package checks, including binary imports.
    let snapshot = EnvironmentSnapshot { env_id, family: selected.into(), lock_sha256: lock_hash,
        python_executable: executable.clone(), site_packages: environment.join("Lib/site-packages"), python_sha256: sha256_file(&executable)?,
        supported_program: family.supported_program.clone(), packages: family.wheels.iter().map(|w| PackageVersion {
            distribution: w.distribution.clone(), version: w.version.clone() }).collect() };
    if !verify(&snapshot, &base_python)? { return Err("maintenance.dependencies.install_failed_old_environment_preserved".into()); }
    tree::write_json(&environment.join("ready.json"), &snapshot)?;
    state.pending = Some(snapshot.clone());
    tree::atomic_write_json(&context.directory("deps")?.join(format!("{selected}.json")), &state)?;
    Ok(snapshot)
}

#[cfg(test)]
pub(super) mod tests;
