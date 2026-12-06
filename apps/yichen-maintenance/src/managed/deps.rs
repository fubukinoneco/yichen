//! Cache-only observation and explicitly requested immutable environment preparation.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use crate::{MaintenanceResult, dependencies::{DependencyProfile, DependencyReport, DEPENDENCY_CATALOG}, manifest::{PortableRelease, lower_hex, sha256_file}, tree};
use super::{ManagedContext, Lease, read_bytes, read_json, now_ms, safe_name, download::{self, Download}, archive};

pub const LOCK_FILE: &str = "runtime/maintenance/dependencies.json";
const CACHE_FILE: &str = "dependency-check.json";
const BUNDLED_WHEELHOUSE: &str = "runtime/maintenance/sovits-wheels";
pub(crate) const SOVITS_FAMILY: &str = "shared-gpu";
const SOVITS_021_COMPATIBLE_LOCK: &str = "7b76435466d2e5f6217c3e055ed72299e33076a77346bf880aaa6327edd1474a";
pub(crate) const EXPECTED_DEPENDENCY_BUILD: &str = "YICHEN_MAINTENANCE_DEPENDENCY_BUILD";
const SOVITS_PROGRAM: &str = "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal";
const SOVITS_WORKER: &str = "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/sovits_worker.py";
const PYTHON_TAR_NAME: &str = "cpython-3.10.16+20241219-x86_64-pc-windows-msvc-shared-install_only.tar.gz";
const PYTHON_TAR_SHA256: &str = "10f7221c5eaa1bb78c24aeff00a4a34234ca8ec8ae038c4052acfdd65ab71966";
const PYTHON_TAR_SIZE: u64 = 38_932_005;
const PYTHON_TAR_EXPANDED: u64 = 125_074_130;
const PYTHON_TAR_EXECUTABLE: &str = "python/python.exe";

mod probe;
mod update_job;
#[cfg(windows)]
mod install_process;
pub use update_job::{UpdateJob, UpdateJobView};

const INSTALL_COMMAND_BUDGET: Duration = Duration::from_secs(45 * 60);
const INSTALL_TIMEOUT: &str = "maintenance.dependencies.install_timeout_old_environment_preserved";
pub const INSTALL_SHUTDOWN_UNCONFIRMED: &str = "maintenance.dependencies.install_shutdown_unconfirmed";
const INSTALL_TIMEOUT_EXIT: i32 = 21;
const INSTALL_SHUTDOWN_UNCONFIRMED_EXIT: i32 = 22;

/// Private updater/observer protocol for the sealed `update-deps` invocation.
pub fn preparation_error_exit_code(error: &str) -> i32 {
    match error {
        INSTALL_TIMEOUT => INSTALL_TIMEOUT_EXIT,
        INSTALL_SHUTDOWN_UNCONFIRMED => INSTALL_SHUTDOWN_UNCONFIRMED_EXIT,
        _ => 2,
    }
}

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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DependencyArtifact {
    Vendor(Download),
    Bundled(BundledWheel),
}

impl DependencyArtifact {
    fn name(&self) -> &str {
        match self { Self::Vendor(file) => &file.name, Self::Bundled(file) => &file.name }
    }
    fn sha256(&self) -> &str {
        match self { Self::Vendor(file) => &file.sha256, Self::Bundled(file) => &file.sha256 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundledWheel { name: String, bundled: bool, size_bytes: u64, sha256: String }

fn bundled_identity(name: &str) -> Option<(&'static str, &'static str)> {
    match name {
        "jieba_fast-0.53-cp310-cp310-win_amd64.whl" => Some(("jieba-fast", "0.53")),
        "jieba-0.42.1-py3-none-any.whl" => Some(("jieba", "0.42.1")),
        "g2p_en-2.1.0+yichen.1-py3-none-any.whl" => Some(("g2p-en", "2.1.0+yichen.1")),
        _ => None,
    }
}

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
            for wheel in &family.wheels {
                let distribution = wheel.distribution.to_lowercase().replace('_', "-");
                match &wheel.artifact {
                    DependencyArtifact::Vendor(artifact) => {
                        artifact.validate()?;
                        if bundled_identity(&artifact.name).is_some() {
                            return Err("maintenance.dependencies.wheel_lock_invalid".into());
                        }
                    }
                    DependencyArtifact::Bundled(artifact) => {
                        download::validate_identity(&artifact.name, artifact.size_bytes, &artifact.sha256, 32 * 1024 * 1024)?;
                        if !artifact.bundled || family.family != SOVITS_FAMILY
                            || bundled_identity(&artifact.name) != Some((distribution.as_str(), wheel.version.as_str())) {
                            return Err("maintenance.dependencies.wheel_lock_invalid".into());
                        }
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

fn load_bundled_wheels<'a>(context: &ManagedContext, wheels: &'a [WheelLock]) -> MaintenanceResult<BTreeMap<&'a str, Vec<u8>>> {
    let bundled: BTreeMap<_, _> = wheels.iter().filter_map(|wheel| match &wheel.artifact {
        DependencyArtifact::Bundled(file) => Some((file.name.as_str(), file)),
        DependencyArtifact::Vendor(_) => None,
    }).collect();
    if bundled.is_empty() { return Ok(BTreeMap::new()); }

    let release = PortableRelease::read(&context.resource_root)?;
    if release.build_id.as_deref() != Some(&context.build_id) {
        return Err("maintenance.managed.active_build_changed".into());
    }
    let prefix = format!("{BUNDLED_WHEELHOUSE}/");
    let mut sealed = BTreeSet::new();
    for entry in &release.program_files {
        if !entry.path.get(..prefix.len()).is_some_and(|part| part.eq_ignore_ascii_case(&prefix)) { continue; }
        let name = entry.path.strip_prefix(&prefix).ok_or("maintenance.dependencies.bundled_wheel_inventory_mismatch")?;
        let wheel = bundled.get(name).ok_or("maintenance.dependencies.bundled_wheel_inventory_mismatch")?;
        if !sealed.insert(name) || entry.size_bytes != wheel.size_bytes || entry.sha256 != wheel.sha256 {
            return Err("maintenance.dependencies.bundled_wheel_lock_mismatch".into());
        }
    }
    if sealed.len() != bundled.len() { return Err("maintenance.dependencies.bundled_wheel_not_sealed".into()); }

    let wheelhouse = context.resource_root.join(BUNDLED_WHEELHOUSE);
    if !wheelhouse.try_exists().map_err(|_| "maintenance.path_unavailable")? {
        return Err("maintenance.dependencies.bundled_wheel_missing".into());
    }
    tree::canonical_root(&wheelhouse)?;
    let mut found = BTreeSet::new();
    for entry in fs::read_dir(&wheelhouse).map_err(|_| "maintenance.path_unavailable")? {
        let name = entry.map_err(|_| "maintenance.path_unavailable")?.file_name();
        let (expected, _) = name.to_str().and_then(|name| bundled.get_key_value(name))
            .ok_or("maintenance.dependencies.bundled_wheel_inventory_mismatch")?;
        found.insert(*expected);
    }
    if found.len() != bundled.len() { return Err("maintenance.dependencies.bundled_wheel_missing".into()); }

    // Keep the verified bytes, not a mutable source path. These never enter the download cache.
    bundled.into_iter().map(|(name, wheel)| {
        let bytes = read_bytes(&wheelhouse.join(name), wheel.size_bytes)?;
        if bytes.len() as u64 != wheel.size_bytes || format!("{:x}", Sha256::digest(&bytes)) != wheel.sha256 {
            return Err("maintenance.dependencies.bundled_wheel_integrity_failed".into());
        }
        Ok((name, bytes))
    }).collect()
}

/// Explain release blockers before asking for consent; preparation rechecks the sealed lock.
pub(crate) fn preparation_blockers(context: &ManagedContext, selected: &str) -> MaintenanceResult<Vec<String>> {
    let selected = update_family(selected)?;
    let (lock, _) = lock(context)?;
    let family = lock.families.into_iter().find(|family| family.family == selected)
        .ok_or("maintenance.dependencies.family_invalid")?;
    Ok(family.blockers)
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

const MAX_FAMILY_STATE_BYTES: u64 = 256 * 1024;

struct DependencyRecordStaging { path: PathBuf, file: Option<File> }

impl Drop for DependencyRecordStaging {
    fn drop(&mut self) {
        drop(self.file.take());
        if tree::safe_file(&self.path).is_ok() { let _ = fs::remove_file(&self.path); }
    }
}

// Both callers hold dependencies.lock; a crashed disposable staging slot is not a pending receipt.
fn write_family_state(context: &ManagedContext, family: &str, record: &FamilyState) -> MaintenanceResult<()> {
    if !valid_family(family) { return Err("maintenance.dependencies.family_invalid".into()); }
    let path = context.directory("deps")?.join(format!("{family}.json"));
    write_dependency_record(&path, record, MAX_FAMILY_STATE_BYTES)
}

// The caller holds the record's exclusive dependency/check lease, not the application lock.
fn write_dependency_record(path: &Path, record: &impl Serialize, max_bytes: u64) -> MaintenanceResult<()> {
    let bytes = serde_json::to_vec_pretty(record).map_err(|_| "maintenance.dependencies.state_invalid")?;
    if bytes.len() as u64 > max_bytes { return Err("maintenance.dependencies.state_invalid".into()); }
    if path.exists() { tree::safe_file(&path)?; }
    // This one reserved slot is never an authority. Old generic .next.json files
    // remain untouched; only the dependency owner, under its lease, reuses this slot.
    let temporary = path.with_extension("staging.json");
    match fs::symlink_metadata(&temporary) {
        Ok(metadata) => {
            tree::safe_file(&temporary)?;
            if metadata.len() > max_bytes { return Err("maintenance.dependencies.state_staging_invalid".into()); }
            fs::remove_file(&temporary).map_err(|_| "maintenance.dependencies.state_staging_unavailable")?;
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
        Err(_) => return Err("maintenance.dependencies.state_staging_unavailable".into()),
    }
    let file = OpenOptions::new().write(true).create_new(true).open(&temporary)
        .map_err(|_| "maintenance.dependencies.state_staging_unavailable")?;
    let mut staged = DependencyRecordStaging { path: temporary, file: Some(file) };
    let file = staged.file.as_mut().expect("new dependency state file");
    file.write_all(&bytes).and_then(|_| file.sync_all())
        .map_err(|_| "maintenance.dependencies.state_staging_unavailable")?;
    drop(staged.file.take());
    fs::rename(&staged.path, path).map_err(|_| "maintenance.dependencies.state_commit_failed")?;
    Ok(())
}

fn state(context: &ManagedContext, family: &str) -> MaintenanceResult<FamilyState> {
    let record = read_state_record(context, family)?;
    for snapshot in record.active.iter().chain(&record.pending) { validate_snapshot(context, family, snapshot, false)?; }
    Ok(record)
}

fn read_state_record(context: &ManagedContext, family: &str) -> MaintenanceResult<FamilyState> {
    if !valid_family(family) { return Err("maintenance.dependencies.family_invalid".into()); }
    let path = context.state_root.join(format!("deps/{family}.json"));
    match fs::symlink_metadata(&path) {
        Ok(_) => {},
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(FamilyState { schema_version: 1, ..FamilyState::default() });
        }
        Err(_) => return Err("maintenance.dependencies.state_unreadable".into()),
    }
    let record: FamilyState = read_json(&path, MAX_FAMILY_STATE_BYTES)?;
    if record.schema_version != 1 { return Err("maintenance.dependencies.state_invalid".into()); }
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

fn program_supported(context: &ManagedContext, family: &FamilyLock, lock_hash: &str) -> MaintenanceResult<bool> {
    let version = semver::Version::parse(&context.version)
        .map_err(|_| "maintenance.dependencies.program_version_invalid")?;
    let declared = semver::VersionReq::parse(&family.supported_program)
        .map_err(|_| "maintenance.dependencies.lock_invalid")?;
    // Extend compatibility without rewriting the unchanged lock or cached environment receipts.
    Ok(declared.matches(&version)
        || (family.family == SOVITS_FAMILY && lock_hash == SOVITS_021_COMPATIBLE_LOCK
            && version.major == 0 && version.minor == 2 && version.patch >= 1 && version.pre.is_empty()))
}

fn admitted_snapshot(context: &ManagedContext, snapshot: &EnvironmentSnapshot, family: &FamilyLock, lock_hash: &str) -> MaintenanceResult<bool> {
    if family.admission != "admitted" || snapshot.lock_sha256 != lock_hash || !program_supported(context, family, lock_hash)? { return Ok(false); }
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
        let mut record = read_state_record(context, family_name)?;
        let mut promoted = false;
        let mut pending_failure = None;
        if let Some(pending) = record.pending.as_ref().filter(|_| lease.is_some()) {
            let promotion = (|| -> MaintenanceResult<Option<FamilyState>> {
                validate_snapshot(context, family_name, pending, false)?;
                if !admitted_snapshot(context, pending, family, &current_lock_sha256)? { return Ok(None); }
                if sha256_file(&pending.python_executable)? != pending.python_sha256 {
                    return Err("maintenance.dependencies.python_integrity_failed".into());
                }
                let next = FamilyState { schema_version: 1, active: Some(pending.clone()), pending: None };
                write_family_state(context, family_name, &next)?;
                Ok(Some(next))
            })();
            match promotion {
                Ok(Some(next)) => { record = next; promoted = true; },
                Ok(None) => {},
                Err(error) => pending_failure = Some(error),
            }
        }
        if let Some(active) = record.active {
            if !promoted { validate_snapshot(context, family_name, &active, false)?; }
            if admitted_snapshot(context, &active, family, &current_lock_sha256)? {
                if !promoted && sha256_file(&active.python_executable)? != active.python_sha256 {
                    return Err("maintenance.dependencies.python_integrity_failed".into());
                }
                if family_name == SOVITS_FAMILY { snapshot.gpu = Some(active); } else { snapshot.cpu = Some(active); }
                break;
            }
        }
        if let Some(error) = pending_failure { return Err(error); }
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
    Ok(lock.families.iter().map(|family| {
        let state = match state(context, &family.family) {
            Ok(state) => state,
            Err(code) => return ManagedEnvironmentStatus { family: family.family.clone(), state: "repair_required".into(),
                active_env_id: None, pending_env_id: None, blockers: vec![code] },
        };
        let incompatible = state.active.iter().chain(&state.pending).any(|s| !admitted_snapshot(context, s, family, &current_lock_sha256).unwrap_or(false));
        ManagedEnvironmentStatus { family: family.family.clone(),
            state: if incompatible { "incompatible" } else if state.pending.is_some() { "restart_required" } else if state.active.is_some() { "prepared_not_inference_verified" }
                else if family.admission == "blocked" { "not_configured" } else { "not_installed" }.into(),
            active_env_id: state.active.map(|s| s.env_id), pending_env_id: state.pending.map(|s| s.env_id), blockers: family.blockers.clone() }
    }).collect())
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
        let report = crate::dependencies::inspect_installed_dependencies(context, profile, all)?;
        let managed = match statuses(context) {
            Ok(status) => status,
            Err(error) if error == "maintenance.managed.control_not_sealed" => vec![ManagedEnvironmentStatus {
                family: "shared-gpu".into(), state: "not_configured".into(), active_env_id: None, pending_env_id: None,
                blockers: vec![error] }],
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
    write_dependency_record(&context.state_root.join(CACHE_FILE), &record, 4 * 1024 * 1024)?;
    read_cache(context)
}

fn clean_python(program: &Path) -> Command {
    let mut command = Command::new(program);
    for key in ["PYTHONPATH", "PYTHONHOME", "VIRTUAL_ENV", "CONDA_PREFIX", "PIP_INDEX_URL", "PIP_EXTRA_INDEX_URL", "PIP_TARGET", "PIP_PREFIX"] {
        command.env_remove(key);
    }
    command.env("PYTHONNOUSERSITE", "1").env("PIP_CONFIG_FILE", "nul").stdin(Stdio::null());
    command
}

#[cfg(windows)]
fn execute(command: &Command, deadline: Instant) -> MaintenanceResult<()> {
    use install_process::Failure;
    let status = install_process::run(command, deadline).map_err(|error| match error {
        Failure::Launch | Failure::Observation => "maintenance.dependencies.process_failed",
        Failure::Deadline => INSTALL_TIMEOUT,
        Failure::ShutdownUnconfirmed => INSTALL_SHUTDOWN_UNCONFIRMED,
    })?;
    if status != 0 { return Err("maintenance.dependencies.install_failed_old_environment_preserved".into()); }
    Ok(())
}

#[cfg(not(windows))]
fn execute(_command: &Command, _deadline: Instant) -> MaintenanceResult<()> {
    Err("maintenance.dependencies.process_failed".into())
}

fn create_environment(base_python: &Path, environment: &Path, deadline: Instant) -> MaintenanceResult<PathBuf> {
    execute(clean_python(base_python).args(["-I", "-X", "utf8=1", "-m", "venv", "--copies", "--without-pip"]).arg(environment), deadline)?;
    let executable = environment.join("Scripts/python.exe");
    // Python 3.10 venv omits -I when bootstrapping pip, which then tries to scan the verbatim cwd plus ".".
    execute(clean_python(&executable).args(["-I", "-X", "utf8=1", "-m", "ensurepip", "--upgrade", "--default-pip"])
        .current_dir(environment), deadline)?;
    Ok(executable)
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
        .env("PYTHONUTF8", "1").env("CUDA_VISIBLE_DEVICES", "-1").env("NLTK_DATA", runtime.join("nltk_data"))
        .env("TORCHINDUCTOR_CACHE_DIR", scratch.join("torch-inductor"))
        .env("YICHEN_SOVITS_DEPENDENCY_PROGRESS", "1");
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "LANG"] {
        if let Some(value) = std::env::var_os(key) { command.env(key, value); }
    }
    for key in ["TEMP", "TMP", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "HF_HOME", "TORCH_HOME", "XDG_CACHE_HOME", "NUMBA_CACHE_DIR", "MPLCONFIGDIR"] {
        command.env(key, &scratch);
    }
    probe::run(&mut command, &snapshot.packages, probe::BUDGET)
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

fn stage_locked_wheels(wheels: &[WheelLock], cached: &[PathBuf], bundled: &BTreeMap<&str, Vec<u8>>, work: &Path) -> MaintenanceResult<PathBuf> {
    let mut requirements = String::new();
    let mut cached = cached.iter();
    for wheel in wheels {
        let name = wheel.artifact.name();
        let target = work.join(name);
        match &wheel.artifact {
            DependencyArtifact::Vendor(_) => {
                let source = cached.next().ok_or("maintenance.dependencies.download_batch_invalid")?;
                fs::copy(source, target).map_err(|_| "maintenance.dependencies.wheel_copy_failed")?;
            }
            DependencyArtifact::Bundled(_) => {
                let bytes = bundled.get(name).ok_or("maintenance.dependencies.bundled_wheel_missing")?;
                fs::write(target, bytes).map_err(|_| "maintenance.dependencies.wheel_copy_failed")?;
            }
        }
        requirements.push_str(&format!("{}=={} --hash=sha256:{}\n", wheel.distribution, wheel.version, wheel.artifact.sha256()));
    }
    let path = work.join("requirements.txt");
    fs::write(&path, requirements).map_err(|_| "maintenance.dependencies.lock_write_failed")?;
    Ok(path)
}

fn create_install_stage(context: &ManagedContext, env_id: &str) -> MaintenanceResult<(PathBuf, PathBuf)> {
    if !safe_name(env_id) { return Err("maintenance.dependencies.install_stage_invalid".into()); }
    let environment = context.directory("deps/env")?.join(env_id);
    let work = context.directory("deps/work")?.join(env_id);
    // Never reopen a previous attempt, even if an otherwise valid ID collides.
    fs::create_dir(&environment).and_then(|()| fs::create_dir(&work))
        .map_err(|_| "maintenance.dependencies.install_stage_unavailable")?;
    tree::canonical_root(&environment)?;
    tree::canonical_root(&work)?;
    Ok((environment, work))
}

/// Only the independent helper calls this function after explicit user selection.
pub fn prepare(context: &ManagedContext, selected: &str) -> MaintenanceResult<EnvironmentSnapshot> {
    prepare_with_download(context, selected, |downloads| {
        let cached = if downloads.is_empty() {
            Vec::new()
        } else {
            download::transfer_heading(format_args!("\u{83b7}\u{53d6}\u{4f9d}\u{8d56}\u{6587}\u{4ef6} / Preparing dependency files ({})", downloads.len()));
            download::obtain_many(context, downloads, &download::TransferClient::new()?)?
        };
        download::transfer_heading(format_args!("\u{51c6}\u{5907}\u{9694}\u{79bb}\u{73af}\u{5883} / Preparing the isolated environment"));
        Ok(cached)
    },
        |snapshot, base_python| probe_environment(context, snapshot, base_python))
}

fn prepare_with_download(
    context: &ManagedContext, selected: &str,
    obtain: impl FnOnce(&[Download]) -> MaintenanceResult<Vec<PathBuf>>,
    mut verify: impl FnMut(&EnvironmentSnapshot, &Path) -> MaintenanceResult<bool>,
) -> MaintenanceResult<EnvironmentSnapshot> {
    let selected = update_family(selected)?;
    let (lock, lock_hash) = lock(context)?;
    let family = lock.families.iter().find(|f| f.family == selected).ok_or("maintenance.dependencies.family_invalid")?;
    if family.admission != "admitted" { return Err("maintenance.dependencies.release_lock_not_admitted".into()); }
    if !program_supported(context, family, &lock_hash)? {
        return Err("maintenance.dependencies.program_incompatible".into());
    }
    let python = family.python.as_ref().ok_or("maintenance.dependencies.python_not_locked")?;
    let bundled = load_bundled_wheels(context, &family.wheels)?;
    let _lease = Lease::acquire(context, "dependencies.lock")?;
    let mut state = read_state_record(context, selected)?;
    if let Some(active) = &state.active { validate_snapshot(context, selected, active, true)?; }
    let index = context.state_root.join("deps/py/index").join(format!("{}.json", python.archive.sha256));
    let mut verified_base = None;
    let mut pending_failure = None;
    for (pending, existing) in state.pending.iter().map(|snapshot| (true, snapshot))
        .chain(state.active.iter().map(|snapshot| (false, snapshot))) {
        let reusable = (|| -> MaintenanceResult<bool> {
            if pending { validate_snapshot(context, selected, existing, true)?; }
            if !admitted_snapshot(context, existing, family, &lock_hash)? { return Ok(false); }
            if sha256_file(&existing.python_executable)? != existing.python_sha256 {
                return Err("maintenance.dependencies.python_integrity_failed".into());
            }
            Ok(true)
        })();
        match reusable {
            Ok(false) => continue,
            Err(error) if pending => { pending_failure = Some(error); continue; }
            Err(error) => return Err(error),
            Ok(true) => {},
        }
        let base = indexed_base(context, python, &index)?.ok_or("maintenance.dependencies.python_binding_mismatch")?;
        if existing.site_packages.is_dir() && verify(existing, &base)? { return Ok(existing.clone()); }
        // Keep both old directories/records until an independently prepared environment passes.
        verified_base = Some(base);
        break;
    }
    if let Some(error) = pending_failure { return Err(error); }

    let base_python = match verified_base { Some(base) => Some(base), None => indexed_base(context, python, &index)? };
    let mut downloads = Vec::with_capacity(family.wheels.len() + 1);
    if base_python.is_none() { downloads.push(python.archive.clone()); }
    downloads.extend(family.wheels.iter().filter_map(|wheel| match &wheel.artifact {
        DependencyArtifact::Vendor(artifact) => Some(artifact.clone()),
        DependencyArtifact::Bundled(_) => None,
    }));
    let bytes = downloads.iter().try_fold(0u64, |total, artifact| total.checked_add(artifact.size_bytes))
        .and_then(|n| n.checked_mul(2))
        .and_then(|n| n.checked_add(bundled.values().map(|bytes| bytes.len() as u64).sum()))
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
    let (environment, wheels_root) = create_install_stage(context, &env_id)?;
    let requirements_path = stage_locked_wheels(&family.wheels, wheel_paths, &bundled, &wheels_root)?;
    // The base and venv are created in their final paths; neither is moved after creation.
    let deadline = Instant::now() + INSTALL_COMMAND_BUDGET;
    let executable = create_environment(&base_python, &environment, deadline)?;
    execute(clean_python(&executable).args(["-I", "-X", "utf8=1", "-m", "pip", "--isolated", "--no-input", "--disable-pip-version-check",
        "install", "--progress-bar", "off", "--no-index", "--no-cache-dir", "--require-hashes", "--only-binary=:all:", "--find-links"])
        .arg(&wheels_root).arg("-r").arg(&requirements_path), deadline)?;
    execute(clean_python(&executable).args(["-I", "-X", "utf8=1", "-m", "pip", "--isolated", "--no-input", "check"]), deadline)?;
    // The runtime probe owns the exact ABI, sys.path and package checks, including binary imports.
    let snapshot = EnvironmentSnapshot { env_id, family: selected.into(), lock_sha256: lock_hash,
        python_executable: executable.clone(), site_packages: environment.join("Lib/site-packages"), python_sha256: sha256_file(&executable)?,
        supported_program: family.supported_program.clone(), packages: family.wheels.iter().map(|w| PackageVersion {
            distribution: w.distribution.clone(), version: w.version.clone() }).collect() };
    if !verify(&snapshot, &base_python)? { return Err("maintenance.dependencies.install_failed_old_environment_preserved".into()); }
    tree::write_json(&environment.join("ready.json"), &snapshot)?;
    state.pending = Some(snapshot.clone());
    write_family_state(context, selected, &state)?;
    Ok(snapshot)
}

#[cfg(test)]
pub(super) mod tests;
