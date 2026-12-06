//! Finite offline dependency inspection. No package execution or installation.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::manifest::{PortableRelease, ReleaseFile, lower_hex, sha256_file, valid_program_path};
use crate::{MaintenanceResult, builtin_models, tree};

mod system;
mod windows_command_sandbox;
mod windows_powershell;

pub const DEPENDENCY_CATALOG: &str = "dependency-catalog.json";
const WEBVIEW2_PREFIX: &str = "runtime/webview2";
const WEBVIEW2_MANIFEST: &str = "runtime/webview2-runtime-manifest.json";
const WEBVIEW2_SELECTION: &str = "runtime/webview2-selection.json";
const FURNACE_ROOT: &str = "runtime/beichen-sidecar/_internal/core/shared/local_llm";
const FURNACE_OPENMP_NAME: &str = "libomp140.x86_64.dll";
const FURNACE_OPENMP_SIDECAR: &str = "runtime/beichen-sidecar/_internal/libomp140.x86_64.dll";
const FURNACE_OPENMP_COMPANIONS: [&str; 3] = [FURNACE_OPENMP_SIDECAR,
    "docs/third-party/furnace-reviewer/LLVM-OpenMP-20.1.8-LICENSE.txt",
    "docs/third-party/furnace-reviewer/LLVM-OpenMP-20.1.8-SOURCE.md"];
const REVIEWER_MODEL: &str = "runtime/model-assets/models/qwen3.5-0.8b-q8_0/Qwen3.5-0.8B-Q8_0.gguf";
const MAX_CATALOG_BYTES: u64 = 16 * 1024 * 1024;
const MAX_INSTALLER_REPORT_BYTES: usize = 512 * 1024;
const INSTALLER_REPORT_LINE_WORDS: usize = 768;
const CORE_IDS: &[&str] = &[
    "desktop-runtime",
    "beichen-runtime",
    "workbench-runtime",
    "postgresql-runtime",
    "webview2-runtime",
    "data-chart-runtime",
    "vc-runtime",
];
const OPTIONAL_IDS: &[&str] = &[
    "speech-runtime",
    "speech-tts",
    "speech-stt",
    "ocr-runtime",
    "sovits-runtime-cpu",
    "sovits-weights",
    "llama-runtime",
    "local-llm-weights",
    "sovits-runtime-gpu",
    "nvidia-driver",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyProfile {
    #[default]
    CoreOnly,
    Cpu,
    GpuFp32,
    GpuFp16,
}

impl FromStr for DependencyProfile {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "core_only" => Ok(Self::CoreOnly),
            "cpu" => Ok(Self::Cpu),
            "gpu_fp32" => Ok(Self::GpuFp32),
            "gpu_fp16" => Ok(Self::GpuFp16),
            _ => Err("maintenance.dependencies.profile_invalid".into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    CoreRuntime,
    OptionalRuntime,
    ModelWeights,
    DriverGuidance,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyState {
    Satisfied,
    NotSelected,
    Missing,
    IntegrityError,
    Incompatible,
    LicenseNotAdmitted,
    UserActionRequired,
    Unknown,
}

impl DependencyState {
    fn label(&self) -> &'static str {
        match self {
            Self::Satisfied => "\u{5df2}\u{6ee1}\u{8db3} / ready (files/registration only)",
            Self::NotSelected => "\u{672a}\u{9009}\u{62e9} / not selected",
            Self::Missing => "\u{7f3a}\u{5931} / missing",
            Self::IntegrityError => "\u{5b8c}\u{6574}\u{6027}\u{9519}\u{8bef} / integrity error",
            Self::Incompatible => "\u{4e0d}\u{517c}\u{5bb9} / incompatible",
            Self::LicenseNotAdmitted => {
                "\u{8bb8}\u{53ef}\u{672a}\u{51c6}\u{5165} / license not admitted"
            }
            Self::UserActionRequired => {
                "\u{9700}\u{8981}\u{7528}\u{6237}\u{660e}\u{786e}\u{64cd}\u{4f5c} / explicit user action required"
            }
            Self::Unknown => {
                "\u{672a}\u{77e5}\u{ff0f}\u{672a}\u{9a8c}\u{8bc1} / unknown / not verified"
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileLock {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DependencyProbe {
    ReleaseFiles {
        paths: Vec<String>,
    },
    ReleasePrefix {
        prefix: String,
        required_paths: Vec<String>,
        exclude_prefixes: Vec<String>,
    },
    LockedFiles {
        files: Vec<FileLock>,
        required_paths: Vec<String>,
    },
    Webview2Registry,
    Webview2SystemRegistered {
        required_version: String,
    },
    VcRuntime,
    Unavailable {
        reason: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyArtifact {
    pub id: String,
    pub kind: ArtifactKind,
    pub profiles: Vec<DependencyProfile>,
    pub version: Option<String>,
    pub license: Option<String>,
    pub redistribution: String,
    pub compressed_size_bytes: Option<u64>,
    pub archive_sha256: Option<String>,
    pub installed_size_bytes: Option<u64>,
    pub packaging_preference: String,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "startup_flag")]
    pub startup_required: Option<bool>,
    pub source_urls: Vec<String>,
    pub guidance: Vec<String>,
    pub depends_on: Vec<String>,
    pub probe: DependencyProbe,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyCatalog {
    pub schema_version: u32,
    pub platform: String,
    pub sources: Vec<FileLock>,
    pub artifacts: Vec<DependencyArtifact>,
    pub automatic_download: bool,
    pub automatic_install: bool,
    pub offline_import_supported: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArtifactStatus {
    pub id: String,
    pub kind: ArtifactKind,
    pub required_for_core: bool,
    pub selected: bool,
    pub state: DependencyState,
    pub reason_code: String,
    pub observed_version: Option<String>,
    pub declared_version: Option<String>,
    pub license: Option<String>,
    pub redistribution: String,
    pub compressed_size_bytes: Option<u64>,
    pub installed_size_bytes: Option<u64>,
    pub packaging_preference: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_required: Option<bool>,
    pub source_urls: Vec<String>,
    pub guidance: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DependencyReport {
    pub schema_version: u32,
    pub profile: DependencyProfile,
    pub core_ready: bool,
    pub selected_profile_ready: bool,
    #[serde(default)]
    pub cpu_sovits_required_files_ready: bool,
    pub offline_core_closure: bool,
    pub offline_core_gaps: Vec<String>,
    pub blockers: Vec<String>,
    pub artifacts: Vec<ArtifactStatus>,
    pub files_hashed: u64,
    pub bytes_hashed: u64,
    pub automatic_download: bool,
    pub automatic_install: bool,
    pub offline_import_supported: bool,
    pub inference_tested: bool,
}

impl DependencyReport {
    pub fn render_text(&self) -> String {
        let mut result = format!(
            "\u{6613}\u{8fb0}\u{79bb}\u{7ebf}\u{4f9d}\u{8d56}\u{68c0}\u{67e5} / YiChen offline dependency check\n\u{6838}\u{5fc3}\u{72b6}\u{6001} / Core: {}\n\u{6240}\u{9009}\u{914d}\u{7f6e} / Selected profile: {:?} ({})\n\u{5e72}\u{51c0} Windows \u{79bb}\u{7ebf}\u{6838}\u{5fc3}\u{95ed}\u{5305} / Offline core package closure: {}\n",
            if self.core_ready {
                "\u{672c}\u{673a}\u{5df2}\u{6ee1}\u{8db3} / READY on this machine"
            } else {
                "\u{6838}\u{5fc3}\u{672a}\u{6ee1}\u{8db3}\u{ff0c}\u{4fdd}\u{7559}\u{73b0}\u{6709}\u{5b89}\u{88c5} / NOT READY - keep the current installation unchanged"
            },
            self.profile,
            if self.selected_profile_ready {
                "\u{5df2}\u{6ee1}\u{8db3} / ready"
            } else {
                "\u{90e8}\u{5206}\u{6240}\u{9009}\u{4f9d}\u{8d56}\u{4e0d}\u{53ef}\u{7528} / some selected dependencies are unavailable"
            },
            if self.offline_core_closure {
                "verified"
            } else {
                "\u{5c1a}\u{672a}\u{4ea4}\u{4ed8}\u{ff0f}\u{672a}\u{9a8c}\u{8bc1} / NOT DELIVERED / not proven for clean Windows"
            }
        );
        result.push_str("No download, installation, Python/pip, PATH change or elevation was performed. Model inference and GPU hardware/provider support were not tested.\n\n");
        result.push_str(&format!("CPU SoVITS required locked files: {}. This is separate from redistribution review, selected optional-profile readiness, inference, selected voice and configured reference.\n\n",
            if self.cpu_sovits_required_files_ready { "VERIFIED" } else { "NOT VERIFIED (not selected or incomplete)" }));
        if self
            .offline_core_gaps
            .iter()
            .any(|gap| gap == "webview2_system_registered_runtime_not_bundled")
        {
            result.push_str("WebView2 is an explicitly selected system-runtime dependency for local validation, not a bundled Fixed Runtime or a complete offline release.\n\n");
        }
        result.push_str("\u{672c}\u{6b21}\u{4ec5}\u{68c0}\u{67e5}\u{ff0c}\u{6ca1}\u{6709}\u{4e0b}\u{8f7d}\u{3001}\u{5b89}\u{88c5}\u{3001}\u{4fee}\u{6539} PATH \u{6216}\u{63d0}\u{6743}\u{ff0c}\u{672a}\u{6d4b}\u{8bd5}\u{6a21}\u{578b}\u{63a8}\u{7406}\u{6216} GPU \u{786c}\u{4ef6}\u{3002}\n\n");
        for row in &self.artifacts {
            let category = if self.schema_version == 2 {
                if row.required_for_core {
                    "\u{542f}\u{52a8}\u{5fc5}\u{9700} / STARTUP REQUIRED"
                } else if row.kind == ArtifactKind::ModelWeights {
                    "\u{6a21}\u{578b} / MODEL"
                } else if row.kind == ArtifactKind::DriverGuidance {
                    "\u{9a71}\u{52a8}\u{6307}\u{5f15} / DRIVER GUIDANCE"
                } else if row.packaging_preference == "must_bundle" {
                    "\u{968f}\u{5305} / BUNDLED POLICY"
                } else {
                    "\u{53ef}\u{9009}\u{5916}\u{7f6e} / OPTIONAL EXTERNAL POLICY"
                }
            } else if row.required_for_core {
                "\u{6838}\u{5fc3} / CORE"
            } else {
                "\u{53ef}\u{9009} / OPTIONAL"
            };
            result.push_str(&format!(
                "[{}] {}: {}\n",
                category,
                row.id,
                row.state.label()
            ));
            if let Some(required) = row.startup_required {
                result.push_str(&format!(
                    "  Startup required: {required}; release packaging policy: {}. Policy is not proof of current presence, download, inference or permission.\n",
                    row.packaging_preference));
            }
            result.push_str(&format!("  \u{5b9e}\u{6d4b}\u{7248}\u{672c} / Observed version: {}; \u{6e05}\u{5355}\u{58f0}\u{660e}\u{7248}\u{672c} / declared version: {}; \u{538b}\u{7f29}\u{4e0b}\u{8f7d}\u{91cf} / compressed download: {}; \u{5b89}\u{88c5}\u{5360}\u{7528} / installed size: {}; \u{518d}\u{53d1}\u{884c}\u{8bb8}\u{53ef} / redistribution: {}\n",
                row.observed_version.as_deref().unwrap_or("unknown"), row.declared_version.as_deref().unwrap_or("unknown"),
                size_label(row.compressed_size_bytes), size_label(row.installed_size_bytes), row.redistribution));
            if row.state != DependencyState::Satisfied && row.state != DependencyState::NotSelected
            {
                result.push_str(&format!(
                    "  \u{539f}\u{56e0} / Reason: {} ({})\n",
                    reason_text(&row.reason_code),
                    row.reason_code
                ));
                for instruction in &row.guidance {
                    result.push_str(&format!("  {instruction}\n"));
                }
                for url in &row.source_urls {
                    result.push_str(&format!("  \u{5b98}\u{65b9}\u{6765}\u{6e90}\u{ff0f}\u{6559}\u{7a0b} / Official/source guidance: {url}\n"));
                }
            }
        }
        result.push_str("\nCPU does not require CUDA or an NVIDIA driver. GPU FP32/FP16 are explicit profiles, not automatic CPU fallback or a claim of a validated GPU environment.\nOptional weights are not a Python runtime; private imported voices are not inspected or replaced.\n");
        result.push_str("\u{6838}\u{5fc3}\u{7f3a}\u{9879}\u{987b}\u{7531}\u{7528}\u{6237}\u{6309}\u{5b98}\u{65b9}\u{6307}\u{5f15}\u{5904}\u{7406}\u{ff1b}\u{53ef}\u{9009}\u{7f3a}\u{9879}\u{4ec5}\u{5f71}\u{54cd}\u{5bf9}\u{5e94}\u{80fd}\u{529b}\u{ff0c}\u{4e0d}\u{963b}\u{6b62}\u{6838}\u{5fc3}\u{542f}\u{52a8}\u{3002}\nCPU \u{4e0d}\u{9700}\u{8981} CUDA \u{6216} NVIDIA \u{9a71}\u{52a8}\u{ff1b}GPU FP32/FP16 \u{5c1a}\u{65e0}\u{901a}\u{8fc7}\u{9a8c}\u{8bc1}\u{7684}\u{73af}\u{5883}\u{3002}SoVITS \u{6743}\u{91cd}\u{4e0d}\u{7b49}\u{4e8e} Python \u{73af}\u{5883}\u{ff1b}\u{4e0d}\u{8bfb}\u{53d6}\u{6216}\u{66ff}\u{6362}\u{79c1}\u{6709}\u{58f0}\u{97f3}\u{ff0c}\u{4e0d}\u{63d0}\u{4f9b}\u{81ea}\u{52a8}\u{4e0b}\u{8f7d}\u{3001}\u{5b89}\u{88c5}\u{6216}\u{79bb}\u{7ebf}\u{5305}\u{5bfc}\u{5165}\u{3002}\n");
        result
    }
}

/// Explicit NSIS projection; normal text and JSON stdout remain UTF-8.
pub fn write_installer_report(path: &Path, text: &str) -> MaintenanceResult<()> {
    let name = path.file_name().and_then(|name| name.to_str())
        .filter(|name| valid_program_path(name))
        .ok_or("maintenance.dependency_report_path_invalid")?;
    let parent = tree::canonical_root(path.parent()
        .ok_or("maintenance.dependency_report_path_invalid")?)?;
    let final_newline = !text.ends_with('\n');
    let words = 1 + text.encode_utf16().count() + usize::from(final_newline);
    if text.is_empty() || text.contains('\0') || words > MAX_INSTALLER_REPORT_BYTES / 2 {
        return Err("maintenance.dependency_report_invalid".into());
    }
    let mut bytes = Vec::with_capacity(words * 2);
    bytes.extend_from_slice(&[0xff, 0xfe]);
    let mut column = 0;
    for character in text.chars() {
        if character == '\n' { column = 0; }
        else if character != '\r' {
            if column + character.len_utf16() > INSTALLER_REPORT_LINE_WORDS {
                bytes.extend_from_slice(&[b'\n', 0]);
                column = 0;
            }
            column += character.len_utf16();
        }
        bytes.extend(character.encode_utf16(&mut [0; 2]).iter().flat_map(|word| word.to_le_bytes()));
    }
    if final_newline { bytes.extend_from_slice(&[b'\n', 0]); }
    if bytes.len() > MAX_INSTALLER_REPORT_BYTES {
        return Err("maintenance.dependency_report_invalid".into());
    }
    let mut file = fs::OpenOptions::new().write(true).create_new(true)
        .open(parent.join(name)).map_err(|_| "maintenance.dependency_report_create_failed")?;
    file.write_all(&bytes).and_then(|_| file.sync_all())
        .map_err(|_| "maintenance.dependency_report_write_failed".into())
}

fn reason_text(code: &str) -> &'static str {
    match code {
        "maintenance.dependencies.files_missing" => {
            "\u{6587}\u{4ef6}\u{672a}\u{627e}\u{5230}\u{ff0c}\u{8bf7}\u{4ece}\u{539f}\u{53d1}\u{884c}\u{5305}\u{6062}\u{590d}\u{ff1b}\u{4e0d}\u{8981}\u{5168}\u{5c40} pip \u{5b89}\u{88c5}\u{6216}\u{8986}\u{76d6}\u{65e7}\u{73af}\u{5883}\u{3002}"
        }
        "maintenance.dependencies.file_integrity_failed" => {
            "\u{6587}\u{4ef6}\u{6216}\u{5c01}\u{5b58}\u{6458}\u{8981}\u{4e0d}\u{7b26}\u{ff0c}\u{505c}\u{6b62}\u{4f7f}\u{7528}\u{6b64}\u{5019}\u{9009}\u{ff0c}\u{4fdd}\u{7559}\u{73b0}\u{6709}\u{73af}\u{5883}\u{3002}"
        }
        "maintenance.dependencies.presence_or_version_not_confirmed" => {
            "\u{4e0d}\u{80fd}\u{786e}\u{8ba4}\u{5b58}\u{5728}\u{6027}\u{6216}\u{7248}\u{672c}\u{ff1b}\u{672a}\u{77e5}\u{4e0d}\u{7b49}\u{4e8e}\u{5df2}\u{5b89}\u{88c5}\u{3002}"
        }
        "maintenance.dependencies.webview2_fixed_runtime_not_bundled" => {
            "The sealed package-local Fixed WebView2 Runtime is missing. System registration does not satisfy the bundled-runtime contract."
        }
        "maintenance.dependencies.webview2_system_version_mismatch" => {
            "The official loader's available system WebView2 version does not exactly match the selected target. A newer or older version is not silently substituted."
        }
        "maintenance.dependencies.webview2_system_runtime_not_confirmed" => {
            "The official loader could not confirm the exact selected system WebView2 Runtime. No download or installation was performed."
        }
        "maintenance.dependencies.gpu_profile_not_validated"
        | "maintenance.dependencies.hardware_and_driver_not_probed" => {
            "GPU \u{73af}\u{5883}/\u{786c}\u{4ef6}/\u{9a71}\u{52a8}\u{672a}\u{83b7}\u{672c}\u{4ea7}\u{54c1}\u{9a8c}\u{8bc1}\u{ff0c}\u{8bf7}\u{4f7f}\u{7528} CPU \u{6216}\u{6309}\u{5b98}\u{65b9}\u{8d44}\u{6599}\u{81ea}\u{884c}\u{786e}\u{8ba4}\u{3002}"
        }
        "maintenance.dependencies.redistribution_not_admitted" => {
            "\u{518d}\u{53d1}\u{884c}\u{8bb8}\u{53ef}\u{672a}\u{51c6}\u{5165}\u{ff0c}\u{4e0d}\u{5ba3}\u{79f0}\u{53ef}\u{7528}\u{3002}"
        }
        "maintenance.dependencies.required_artifact_unavailable" => {
            "\u{524d}\u{7f6e}\u{4f9d}\u{8d56}\u{4e0d}\u{53ef}\u{7528}\u{3002}"
        }
        _ => {
            "\u{4ec5}\u{89c2}\u{5bdf}\u{6587}\u{4ef6}\u{6216}\u{7cfb}\u{7edf}\u{6ce8}\u{518c}\u{4fe1}\u{606f}\u{ff0c}\u{672a}\u{542f}\u{52a8}\u{4f9d}\u{8d56}\u{7a0b}\u{5e8f}\u{3002}"
        }
    }
}

fn size_label(value: Option<u64>) -> String {
    value.map_or_else(|| "unknown".into(), |size| format!("{size} bytes"))
}

impl DependencyCatalog {
    pub fn validate(&self) -> MaintenanceResult<()> {
        self.validate_for_release(false)
    }

    fn validate_for_release(&self, require_openmp_companions: bool) -> MaintenanceResult<()> {
        const INVALID: &str = "maintenance.dependencies.catalog_invalid";
        let has_command_sandbox = self.schema_version == 2 && self.artifacts.iter()
            .any(|artifact| artifact.id == windows_command_sandbox::ID);
        let has_command_tools = has_command_sandbox && self.artifacts.iter()
            .any(|artifact| artifact.id == windows_command_sandbox::TOOLS_ID);
        let has_command_java = has_command_tools && self.artifacts.iter()
            .any(|artifact| artifact.id == windows_command_sandbox::JAVA_ID);
        let has_powershell = self.artifacts.iter().any(|artifact| artifact.id == windows_powershell::ID);
        if !matches!(self.schema_version, 1 | 2)
            || self.platform != "windows-x86_64"
            || self.automatic_download
            || self.automatic_install
            || self.offline_import_supported
            || self.sources.len() > 64
            || self.artifacts.len() != CORE_IDS.len() + OPTIONAL_IDS.len()
                + usize::from(has_command_sandbox) + usize::from(has_command_tools)
                + usize::from(has_command_java) + usize::from(has_powershell)
        {
            return Err(INVALID.into());
        }
        let mut ids = BTreeSet::new();
        for source in &self.sources {
            validate_lock(source)?;
            // A missing command runtime must not invalidate unconditional sources.
            if windows_command_sandbox::owned_path(&source.path) || windows_command_sandbox::tools_owned_path(&source.path)
                || windows_command_sandbox::java_owned_file(&source.path, &source.sha256)
                || windows_powershell::owns(&source.path) {
                return Err(INVALID.into());
            }
        }
        for artifact in &self.artifacts {
            let core = CORE_IDS.contains(&artifact.id.as_str());
            let command_sandbox = artifact.id == windows_command_sandbox::ID;
            let command_tools = artifact.id == windows_command_sandbox::TOOLS_ID;
            let command_java = artifact.id == windows_command_sandbox::JAVA_ID;
            let powershell = artifact.id == windows_powershell::ID;
            if command_sandbox && (!has_command_sandbox || !windows_command_sandbox::valid(artifact)) {
                return Err(INVALID.into());
            }
            if command_tools && (!has_command_tools || !windows_command_sandbox::valid_tools(artifact)) {
                return Err(INVALID.into());
            }
            if command_java && (!has_command_java || !windows_command_sandbox::valid_java(artifact)) {
                return Err(INVALID.into());
            }
            if powershell && !windows_powershell::valid(artifact, self.schema_version) {
                return Err(INVALID.into());
            }
            let startup = if self.schema_version == 2 {
                let expected = core || artifact.id == "ocr-runtime";
                if artifact.startup_required != Some(expected)
                    || !v2_packaging_valid(artifact, require_openmp_companions)
                    || artifact.kind != v2_kind(&artifact.id)
                {
                    return Err(INVALID.into());
                }
                if matches!(artifact.id.as_str(), "sovits-runtime-gpu" | "nvidia-driver")
                    && (!matches!(&artifact.probe, DependencyProbe::Unavailable { reason }
                        if reason == if artifact.id == "sovits-runtime-gpu" { "gpu_profile_not_validated" } else { "hardware_and_driver_not_probed" })
                        || artifact.version.is_some() || artifact.license.is_some()
                        || artifact.archive_sha256.is_some() || artifact.compressed_size_bytes.is_some()
                        || artifact.installed_size_bytes.is_some() || artifact.redistribution != "unknown")
                {
                    return Err(INVALID.into());
                }
                expected
            } else {
                if artifact.startup_required.is_some() {
                    return Err(INVALID.into());
                }
                core
            };
            if (!core && !command_sandbox && !command_tools && !command_java && !powershell
                    && !OPTIONAL_IDS.contains(&artifact.id.as_str()))
                || !ids.insert(artifact.id.clone())
                || (artifact.kind == ArtifactKind::CoreRuntime) != core
                || artifact.profiles.is_empty()
                || artifact.profiles.len() > 4
                || artifact.profiles.iter().collect::<BTreeSet<_>>().len()
                    != artifact.profiles.len()
                || (startup && artifact.profiles.len() != 4)
                || (!startup && artifact.profiles.contains(&DependencyProfile::CoreOnly))
                || !matches!(
                    artifact.redistribution.as_str(),
                    "unknown" | "approved" | "blocked"
                )
                || artifact
                    .archive_sha256
                    .as_deref()
                    .is_some_and(|value| !lower_hex(value, 64))
                || artifact.source_urls.len() > 8
                || artifact.guidance.len() > 8
                || artifact.source_urls.iter().any(|value| {
                    !value.starts_with("https://")
                        || value.len() > 2048
                        || value.chars().any(char::is_control)
                })
                || artifact
                    .guidance
                    .iter()
                    .any(|value| value.len() > 2048 || value.chars().any(char::is_control))
                || artifact.depends_on.len() > 8
                || artifact.depends_on.iter().any(|id| {
                    !CORE_IDS.contains(&id.as_str()) && !OPTIONAL_IDS.contains(&id.as_str())
                        && !(command_tools && id == windows_command_sandbox::ID)
                        && !(command_java && id == windows_command_sandbox::TOOLS_ID)
                })
            {
                return Err(INVALID.into());
            }
            match &artifact.probe {
                DependencyProbe::ReleaseFiles { paths } => {
                    validate_paths(paths)?;
                    if paths.iter().any(|path| windows_powershell::owns(path) || windows_command_sandbox::java_owned_path(path)) {
                        return Err(INVALID.into());
                    }
                }
                DependencyProbe::ReleasePrefix {
                    prefix,
                    required_paths,
                    exclude_prefixes,
                } => {
                    if !valid_program_path(prefix)
                        || exclude_prefixes.iter().any(|path| !within(path, prefix))
                    {
                        return Err(INVALID.into());
                    }
                    validate_paths(required_paths)?;
                    validate_paths(exclude_prefixes)?;
                    if required_paths.iter().any(|path| !within(path, prefix)) {
                        return Err(INVALID.into());
                    }
                    if windows_powershell::owns(prefix) || windows_command_sandbox::java_owned_path(prefix)
                        || required_paths.iter().any(|path| windows_powershell::owns(path) || windows_command_sandbox::java_owned_path(path)) {
                        return Err(INVALID.into());
                    }
                }
                DependencyProbe::LockedFiles {
                    files,
                    required_paths,
                } => {
                    if files.len() > 100_000 {
                        return Err(INVALID.into());
                    }
                    let mut paths = BTreeSet::new();
                    for file in files {
                        validate_lock(file)?;
                        if !paths.insert(file.path.to_ascii_lowercase()) {
                            return Err(INVALID.into());
                        }
                    }
                    validate_paths(required_paths)?;
                    if !powershell && (files.iter().any(|row| windows_powershell::owns(&row.path))
                        || required_paths.iter().any(|path| windows_powershell::owns(path))) {
                        return Err(INVALID.into());
                    }
                    if !command_java && (files.iter().any(|row| windows_command_sandbox::java_owned_file(&row.path, &row.sha256))
                        || required_paths.iter().any(|path| windows_command_sandbox::java_owned_path(path))) {
                        return Err(INVALID.into());
                    }
                    if artifact.id == "webview2-runtime"
                        && (files.iter().any(|file| {
                            !within(&file.path, WEBVIEW2_PREFIX) && file.path != WEBVIEW2_MANIFEST
                        }) || required_paths.iter().any(|path| {
                            !within(path, WEBVIEW2_PREFIX) && path != WEBVIEW2_MANIFEST
                        }))
                    {
                        return Err(INVALID.into());
                    }
                }
                DependencyProbe::Webview2Registry if artifact.id != "webview2-runtime" => {
                    return Err(INVALID.into());
                }
                DependencyProbe::Webview2SystemRegistered { required_version }
                    if artifact.id != "webview2-runtime"
                        || !valid_runtime_version(required_version)
                        || artifact.version.as_deref() != Some(required_version.as_str()) =>
                {
                    return Err(INVALID.into());
                }
                DependencyProbe::VcRuntime if artifact.id != "vc-runtime" => {
                    return Err(INVALID.into());
                }
                DependencyProbe::Unavailable { reason }
                    if !matches!(
                        reason.as_str(),
                        "gpu_profile_not_validated" | "hardware_and_driver_not_probed"
                    ) =>
                {
                    return Err(INVALID.into());
                }
                _ => (),
            }
            if artifact.id == "webview2-runtime"
                && !matches!(
                    &artifact.probe,
                    DependencyProbe::LockedFiles { .. }
                        | DependencyProbe::Webview2Registry
                        | DependencyProbe::Webview2SystemRegistered { .. }
                )
            {
                return Err(INVALID.into());
            }
        }
        for id in CORE_IDS.iter().chain(OPTIONAL_IDS) {
            if !ids.contains(*id) {
                return Err(INVALID.into());
            }
        }
        if self.schema_version == 2 {
            let reviewers = self.artifacts.iter().filter(|artifact| bundled_reviewer(artifact)).count();
            if reviewers == 1 || reviewers == 2 && (self.sources.iter().any(|file|
                within(&file.path.to_ascii_lowercase(), FURNACE_ROOT) || file.path.eq_ignore_ascii_case(REVIEWER_MODEL))
                || !self.artifacts.iter().any(|artifact| artifact.id == "beichen-runtime"
                    && matches!(&artifact.probe, DependencyProbe::ReleasePrefix { prefix, required_paths, exclude_prefixes }
                        if prefix == "runtime/beichen-sidecar" && exclude_prefixes.iter().any(|path| path == FURNACE_ROOT)
                        && !required_paths.iter().any(|path| within(&path.to_ascii_lowercase(), FURNACE_ROOT)))))
            {
                return Err(INVALID.into());
            }
        }
        Ok(())
    }
}

fn startup_flag<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(deserializer).map(Some)
}

fn bundled_reviewer(artifact: &DependencyArtifact) -> bool {
    matches!(artifact.id.as_str(), "llama-runtime" | "local-llm-weights")
        && artifact.packaging_preference == "must_bundle"
}

fn v2_packaging_valid(artifact: &DependencyArtifact, require_openmp_companions: bool) -> bool {
    if bundled_reviewer(artifact) {
        return bundled_reviewer_locks(artifact, require_openmp_companions);
    }
    let expected = match artifact.id.as_str() {
        "nvidia-driver" => "guidance_only",
        "sovits-runtime-cpu" | "sovits-runtime-gpu" | "llama-runtime" | "local-llm-weights" => "optional_external",
        "webview2-runtime" if matches!(artifact.probe, DependencyProbe::Webview2SystemRegistered { .. }) => "system_registered_local_validation_only",
        _ => "must_bundle",
    };
    artifact.packaging_preference == expected
}

fn bundled_reviewer_locks(artifact: &DependencyArtifact, require_openmp_companions: bool) -> bool {
    let DependencyProbe::LockedFiles { files, required_paths } = &artifact.probe else { return false; };
    let paths = files.iter().map(|file| file.path.as_str()).collect::<BTreeSet<_>>();
    if files.iter().any(|file| file.size_bytes == 0) || paths.len() != required_paths.len()
        || paths != required_paths.iter().map(String::as_str).collect()
    {
        return false;
    }
    if artifact.id == "local-llm-weights" {
        return paths == BTreeSet::from([REVIEWER_MODEL]) && artifact.depends_on == ["llama-runtime"];
    }
    let companions = FURNACE_OPENMP_COMPANIONS.iter().filter(|path| paths.contains(**path)).count();
    if (require_openmp_companions || companions > 0) && companions != FURNACE_OPENMP_COMPANIONS.len() {
        return false;
    }
    let prefix = format!("{FURNACE_ROOT}/");
    let mut runtime = None;
    let mut members = BTreeSet::new();
    for path in paths {
        if FURNACE_OPENMP_COMPANIONS.contains(&path) { continue; }
        let Some(relative) = path.strip_prefix(&prefix) else { return false; };
        if matches!(relative, "local_llm_assets.json" | "THIRD_PARTY_NOTICES.md" |
            "licenses/llama.cpp-MIT.txt" | "licenses/Qwen3.5-Apache-2.0.txt") {
            members.insert(relative);
            continue;
        }
        let Some((directory, file)) = relative.strip_prefix("runtime/").and_then(|path| path.split_once('/'))
            else { return false; };
        if !directory.starts_with("llama.cpp-") || !directory.ends_with("-win-cpu-x64")
            || file.contains('/') || (file != "llama-server.exe" && !file.ends_with(".dll"))
            || runtime.replace(directory).is_some_and(|current| current != directory)
        {
            return false;
        }
        members.insert(file);
    }
    if companions > 0 {
        let Some(directory) = runtime else { return false; };
        let internal_path = format!("{prefix}runtime/{directory}/{FURNACE_OPENMP_NAME}");
        let internal = files.iter().find(|file| file.path == internal_path);
        let sidecar = files.iter().find(|file| file.path == FURNACE_OPENMP_SIDECAR);
        if !internal.zip(sidecar).is_some_and(|(left, right)|
            left.size_bytes == right.size_bytes && left.sha256 == right.sha256) {
            return false;
        }
    }
    ["local_llm_assets.json", "THIRD_PARTY_NOTICES.md", "licenses/llama.cpp-MIT.txt", "licenses/Qwen3.5-Apache-2.0.txt",
        "llama-server.exe", "llama.dll", "ggml.dll"].iter().all(|name| members.contains(name))
}

fn v2_kind(id: &str) -> ArtifactKind {
    if CORE_IDS.contains(&id) {
        ArtifactKind::CoreRuntime
    } else {
        match id {
            "speech-tts" | "speech-stt" | "sovits-weights" | "local-llm-weights" => ArtifactKind::ModelWeights,
            "nvidia-driver" => ArtifactKind::DriverGuidance,
            _ => ArtifactKind::OptionalRuntime,
        }
    }
}

fn validate_lock(file: &FileLock) -> MaintenanceResult<()> {
    if !valid_program_path(&file.path) || !lower_hex(&file.sha256, 64) {
        return Err("maintenance.dependencies.file_lock_invalid".into());
    }
    Ok(())
}

fn valid_runtime_version(value: &str) -> bool {
    let parts = value.split('.').collect::<Vec<_>>();
    value.len() <= 64
        && parts.len() == 4
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && part.parse::<u32>().is_ok()
        })
        && parts
            .iter()
            .any(|part| part.parse::<u32>().is_ok_and(|number| number != 0))
}

fn validate_paths(paths: &[String]) -> MaintenanceResult<()> {
    if paths.len() > 1024 || paths.iter().any(|path| !valid_program_path(path)) {
        return Err("maintenance.dependencies.path_invalid".into());
    }
    Ok(())
}

fn within(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

struct FileChecker<'a> {
    root: &'a Path,
    installation: Option<&'a Path>,
    cache: BTreeMap<String, (u64, String)>,
    bytes_hashed: u64,
}

impl FileChecker<'_> {
    fn locate(&self, relative: &str) -> (&Path, PathBuf) {
        if let (Some(installation), Some(model)) = (self.installation, builtin_models::stable_relative(relative)) {
            return (installation, installation.join(builtin_models::ROOT).join(model));
        }
        (self.root, self.root.join(relative))
    }

    fn check(&mut self, expected: &FileLock) -> DependencyState {
        if let Some((length, digest)) = self.cache.get(&expected.path) {
            return if *length == expected.size_bytes && *digest == expected.sha256 {
                DependencyState::Satisfied
            } else {
                DependencyState::IntegrityError
            };
        }
        let (root, path) = self.locate(&expected.path);
        if !path.exists() {
            return DependencyState::Missing;
        }
        let mut parent = path.parent();
        while let Some(directory) = parent {
            if directory == root {
                break;
            }
            if tree::safe_directory(directory).is_err() {
                return DependencyState::IntegrityError;
            }
            parent = directory.parent();
        }
        if tree::safe_file(&path).is_err() {
            return DependencyState::IntegrityError;
        }
        let Ok(before) = fs::metadata(&path) else {
            return DependencyState::Unknown;
        };
        if before.len() != expected.size_bytes {
            return DependencyState::IntegrityError;
        }
        let Ok(digest) = sha256_file(&path) else {
            return DependencyState::Unknown;
        };
        let Ok(after) = fs::metadata(&path) else {
            return DependencyState::Unknown;
        };
        if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
            return DependencyState::IntegrityError;
        }
        self.bytes_hashed = self.bytes_hashed.saturating_add(before.len());
        self.cache
            .insert(expected.path.clone(), (before.len(), digest.clone()));
        if digest == expected.sha256 {
            DependencyState::Satisfied
        } else {
            DependencyState::IntegrityError
        }
    }

    fn presence(&self, paths: &[String]) -> DependencyState {
        for relative in paths {
            let (root, path) = self.locate(relative);
            if !path.exists() {
                return DependencyState::Missing;
            }
            for parent in path.ancestors().take_while(|parent| *parent != root) {
                if parent == path {
                    continue;
                }
                if tree::safe_directory(parent).is_err() {
                    return DependencyState::IntegrityError;
                }
            }
            if tree::safe_file(&path).is_err() {
                return DependencyState::IntegrityError;
            }
        }
        DependencyState::Satisfied
    }

    fn locks(&mut self, files: &[FileLock], required: &[String]) -> DependencyState {
        let present = self.presence(required);
        if present != DependencyState::Satisfied {
            return present;
        }
        if files.is_empty() {
            return DependencyState::Unknown;
        }
        for file in files {
            let result = self.check(file);
            if result != DependencyState::Satisfied {
                return result;
            }
        }
        DependencyState::Satisfied
    }
}

pub fn inspect_dependencies(
    root: &Path,
    profile: DependencyProfile,
) -> MaintenanceResult<DependencyReport> {
    inspect_with_system(root, profile, &system::observe())
}

/// The settings cache is an all-artifact observation, not a CPU/GPU selection change.
pub fn inspect_all_dependencies(root: &Path) -> MaintenanceResult<DependencyReport> {
    inspect_scope(root, None, DependencyProfile::Cpu, &system::observe(), true)
}

pub fn inspect_installed_dependencies(context: &crate::managed::ManagedContext,
    profile: DependencyProfile, all: bool) -> MaintenanceResult<DependencyReport> {
    inspect_scope(&context.resource_root, Some(&context.installation_root), profile, &system::observe(), all)
}

fn inspect_with_system(
    root: &Path,
    profile: DependencyProfile,
    system: &system::SystemObservation,
) -> MaintenanceResult<DependencyReport> {
    inspect_scope(root, None, profile, system, false)
}

fn inspect_scope(root: &Path, installation: Option<&Path>, profile: DependencyProfile,
    system: &system::SystemObservation, all: bool) -> MaintenanceResult<DependencyReport> {
    let root = tree::canonical_root(root)?;
    let release = PortableRelease::read(&root)?;
    release.validate_update_package()?;
    let inventory: BTreeMap<_, _> = release
        .program_files
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    let catalog_file = inventory
        .get(DEPENDENCY_CATALOG)
        .ok_or("maintenance.dependencies.catalog_not_sealed")?;
    if catalog_file.size_bytes > MAX_CATALOG_BYTES {
        return Err("maintenance.dependencies.catalog_too_large".into());
    }
    let mut checker = FileChecker {
        root: &root,
        installation: installation.filter(|_| release.has_detached_builtin_models()),
        cache: BTreeMap::new(),
        bytes_hashed: 0,
    };
    if checker.check(&from_release(catalog_file)) != DependencyState::Satisfied {
        return Err("maintenance.dependencies.catalog_integrity_failed".into());
    }
    let raw = fs::read(root.join(DEPENDENCY_CATALOG))
        .map_err(|_| "maintenance.dependencies.catalog_unreadable")?;
    if raw.len() as u64 != catalog_file.size_bytes
        || format!("{:x}", Sha256::digest(&raw)) != catalog_file.sha256
    {
        return Err("maintenance.dependencies.catalog_changed".into());
    }
    let catalog: DependencyCatalog =
        serde_json::from_slice(&raw).map_err(|_| "maintenance.dependencies.catalog_invalid")?;
    let detached_models = release.has_detached_builtin_models();
    catalog.validate_for_release(detached_models)?;
    if !catalog.artifacts.iter().any(|artifact| artifact.id == windows_powershell::ID)
        && (release.runtime_directories.iter().any(|path| windows_powershell::owns(path))
            || inventory.keys().any(|path| windows_powershell::owns(path)))
    {
        return Err("maintenance.dependencies.catalog_invalid".into());
    }
    if !catalog.artifacts.iter().any(|artifact| artifact.id == windows_command_sandbox::JAVA_ID)
        && (release.runtime_directories.iter().any(|path| windows_command_sandbox::java_owned_path(path))
            || inventory.values().any(|file| windows_command_sandbox::java_owned_file(&file.path, &file.sha256)))
    {
        return Err("maintenance.dependencies.catalog_invalid".into());
    }
    for source in &catalog.sources {
        if inventory.get(source.path.as_str()).is_none_or(|entry| {
            entry.sha256 != source.sha256 || entry.size_bytes != source.size_bytes
        }) || checker.check(source) != DependencyState::Satisfied
        {
            return Err("maintenance.dependencies.source_binding_invalid".into());
        }
    }
    if let Some(required_version) =
        catalog
            .artifacts
            .iter()
            .find_map(|artifact| match &artifact.probe {
                DependencyProbe::Webview2SystemRegistered { required_version } => {
                    Some(required_version)
                }
                _ => None,
            })
    {
        let source = catalog
            .sources
            .iter()
            .find(|file| file.path == WEBVIEW2_SELECTION)
            .ok_or("maintenance.dependencies.webview2_selection_not_sealed")?;
        if source.size_bytes > 1024 * 1024 {
            return Err("maintenance.dependencies.webview2_selection_invalid".into());
        }
        let policy: serde_json::Value = serde_json::from_slice(
            &fs::read(root.join(WEBVIEW2_SELECTION))
                .map_err(|_| "maintenance.dependencies.webview2_selection_invalid")?,
        )
        .map_err(|_| "maintenance.dependencies.webview2_selection_invalid")?;
        if policy["schema_version"] != 1
            || policy["platform"] != "windows-x86_64"
            || policy["distribution_mode"] != "system_registered"
            || policy["required_version"] != required_version.as_str()
        {
            return Err("maintenance.dependencies.webview2_selection_binding_invalid".into());
        }
    }
    let mut artifacts = Vec::new();
    let mut cpu_files = BTreeMap::new();
    for artifact in &catalog.artifacts {
        let core = CORE_IDS.contains(&artifact.id.as_str());
        let startup = artifact.startup_required.unwrap_or(core);
        let selected = all || startup || artifact.profiles.contains(&profile);
        let mut observed_version = None;
        let mut reason = "maintenance.dependencies.files_or_registration_only".to_string();
        let mut state = if !selected {
            DependencyState::NotSelected
        } else {
            match &artifact.probe {
                DependencyProbe::ReleaseFiles { paths } => {
                    let files = paths
                        .iter()
                        .filter_map(|path| {
                            inventory.get(path.as_str()).map(|file| from_release(file))
                        })
                        .collect::<Vec<_>>();
                    if files.len() != paths.len() {
                        DependencyState::Missing
                    } else {
                        checker.locks(&files, paths)
                    }
                }
                DependencyProbe::ReleasePrefix {
                    prefix,
                    required_paths,
                    exclude_prefixes,
                } => {
                    let files = release
                        .program_files
                        .iter()
                        .filter(|file| {
                            within(&file.path, prefix)
                                && !exclude_prefixes
                                    .iter()
                                    .any(|excluded| within(&file.path, excluded))
                        })
                        .map(from_release)
                        .collect::<Vec<_>>();
                    checker.locks(&files, required_paths)
                }
                DependencyProbe::LockedFiles {
                    files,
                    required_paths,
                } => {
                    if artifact.id == windows_command_sandbox::ID {
                        let binding = windows_command_sandbox::inventory_state(&release, &inventory, files);
                        if binding == DependencyState::Satisfied {
                            checker.locks(files, required_paths)
                        } else {
                            binding
                        }
                    } else if artifact.id == windows_command_sandbox::TOOLS_ID {
                        let binding = windows_command_sandbox::tools_inventory_state(&release, &inventory, files);
                        if binding == DependencyState::Satisfied {
                            checker.locks(files, required_paths)
                        } else {
                            binding
                        }
                    } else if artifact.id == windows_command_sandbox::JAVA_ID {
                        let binding = windows_command_sandbox::java_inventory_state(&release, &inventory, files);
                        if binding == DependencyState::Satisfied {
                            checker.locks(files, required_paths)
                        } else {
                            binding
                        }
                    } else if artifact.id == windows_powershell::ID {
                        let binding = windows_powershell::inventory(&release, &inventory, files);
                        if binding == DependencyState::Satisfied {
                            checker.locks(files, required_paths)
                        } else {
                            binding
                        }
                    } else if detached_models && catalog.schema_version == 2
                        && artifact.id == "local-llm-weights" && bundled_reviewer(artifact) {
                        // Detached weights are owned by the sealed model catalog, not by the framework inventory.
                        let model_lock = builtin_models::read_catalog(&release, &root).ok()
                            .and_then(|models| models.into_iter().find(|file| file.path == REVIEWER_MODEL))
                            .map(|file| from_release(&file));
                        if files.len() == 1 && files.first() == model_lock.as_ref() {
                            checker.locks(files, required_paths)
                        } else {
                            DependencyState::IntegrityError
                        }
                    } else if catalog.schema_version == 2 && bundled_reviewer(artifact) {
                        if files.iter().any(|file| !inventory.contains_key(file.path.as_str())) {
                            DependencyState::Missing
                        } else if files.iter().any(|file| inventory.get(file.path.as_str()).is_some_and(|sealed|
                            sealed.sha256 != file.sha256 || sealed.size_bytes != file.size_bytes)) {
                            DependencyState::IntegrityError
                        } else {
                            checker.locks(files, required_paths)
                        }
                    } else if artifact.id != "webview2-runtime" {
                        checker.locks(files, required_paths)
                    } else if !files.iter().any(|file| file.path == WEBVIEW2_MANIFEST)
                        || !catalog
                            .sources
                            .iter()
                            .any(|file| file.path == WEBVIEW2_MANIFEST)
                    {
                        reason =
                            "maintenance.dependencies.webview2_fixed_runtime_not_bundled".into();
                        DependencyState::Missing
                    } else if files
                        .iter()
                        .any(|file| !inventory.contains_key(file.path.as_str()))
                    {
                        DependencyState::Missing
                    } else if files.iter().any(|file| {
                        inventory.get(file.path.as_str()).is_some_and(|sealed| {
                            sealed.sha256 != file.sha256 || sealed.size_bytes != file.size_bytes
                        })
                    }) || release
                        .program_files
                        .iter()
                        .filter(|file| within(&file.path, WEBVIEW2_PREFIX))
                        .count()
                        != files
                            .iter()
                            .filter(|file| within(&file.path, WEBVIEW2_PREFIX))
                            .count()
                    {
                        DependencyState::IntegrityError
                    } else {
                        checker.locks(files, required_paths)
                    }
                }
                DependencyProbe::Webview2Registry => {
                    observed_version = system.webview2_version.clone();
                    reason = "maintenance.dependencies.webview2_fixed_runtime_not_bundled".into();
                    DependencyState::Missing
                }
                DependencyProbe::Webview2SystemRegistered { required_version } => {
                    observed_version = system.webview2_version.clone();
                    match observed_version.as_deref() {
                        Some(version) if version == required_version.as_str() => {
                            reason = "maintenance.dependencies.system_runtime_version_only".into();
                            DependencyState::Satisfied
                        }
                        Some(_) => {
                            reason =
                                "maintenance.dependencies.webview2_system_version_mismatch".into();
                            DependencyState::Incompatible
                        }
                        None => {
                            reason =
                                "maintenance.dependencies.webview2_system_runtime_not_confirmed"
                                    .into();
                            DependencyState::Missing
                        }
                    }
                }
                DependencyProbe::VcRuntime => {
                    let names = [
                        "runtime/beichen-sidecar/_internal/vcruntime140.dll",
                        "runtime/beichen-sidecar/_internal/vcruntime140_1.dll",
                    ];
                    let files = names
                        .iter()
                        .filter_map(|path| inventory.get(path).map(|entry| from_release(entry)))
                        .collect::<Vec<_>>();
                    if files.len() == names.len()
                        && checker.locks(&files, &[]) == DependencyState::Satisfied
                    {
                        DependencyState::Satisfied
                    } else {
                        observed_version = system.vc_version.clone();
                        if observed_version.is_some() {
                            DependencyState::Satisfied
                        } else {
                            DependencyState::Unknown
                        }
                    }
                }
                DependencyProbe::Unavailable {
                    reason: unavailable,
                } => {
                    reason = format!("maintenance.dependencies.{unavailable}");
                    DependencyState::UserActionRequired
                }
            }
        };
        if matches!(artifact.id.as_str(), "sovits-runtime-cpu" | "sovits-weights") {
            cpu_files.insert(artifact.id.as_str(), state == DependencyState::Satisfied);
        }
        if state == DependencyState::Satisfied && !core && artifact.redistribution == "blocked" {
            state = DependencyState::LicenseNotAdmitted;
            reason = "maintenance.dependencies.redistribution_not_admitted".into();
        }
        if reason == "maintenance.dependencies.files_or_registration_only" {
            reason = match state {
                DependencyState::Missing => "maintenance.dependencies.files_missing",
                DependencyState::IntegrityError => "maintenance.dependencies.file_integrity_failed",
                DependencyState::Unknown => {
                    "maintenance.dependencies.presence_or_version_not_confirmed"
                }
                DependencyState::NotSelected => "maintenance.dependencies.optional_not_selected",
                _ => "maintenance.dependencies.files_or_registration_only",
            }
            .into();
        }
        artifacts.push(ArtifactStatus {
            id: artifact.id.clone(),
            kind: artifact.kind.clone(),
            required_for_core: startup,
            selected,
            state,
            reason_code: reason,
            observed_version,
            declared_version: artifact.version.clone(),
            license: artifact.license.clone(),
            redistribution: artifact.redistribution.clone(),
            compressed_size_bytes: artifact.compressed_size_bytes,
            installed_size_bytes: artifact.installed_size_bytes,
            packaging_preference: artifact.packaging_preference.clone(),
            startup_required: artifact.startup_required,
            source_urls: artifact.source_urls.clone(),
            guidance: artifact.guidance.clone(),
        });
    }
    for _ in 0..catalog.artifacts.len() {
        let states = artifacts
            .iter()
            .map(|row| (row.id.clone(), row.state.clone()))
            .collect::<BTreeMap<_, _>>();
        let mut changed = false;
        for (row, artifact) in artifacts.iter_mut().zip(&catalog.artifacts) {
            if row.state == DependencyState::Satisfied
                && artifact
                    .depends_on
                    .iter()
                    .any(|id| states.get(id) != Some(&DependencyState::Satisfied))
            {
                row.state = DependencyState::Incompatible;
                row.reason_code = "maintenance.dependencies.required_artifact_unavailable".into();
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let blockers = artifacts
        .iter()
        .filter(|row| row.required_for_core && row.state != DependencyState::Satisfied)
        .map(|row| row.id.clone())
        .collect::<Vec<_>>();
    let webview2_system = catalog.artifacts.iter().any(|artifact| {
        matches!(
            &artifact.probe,
            DependencyProbe::Webview2SystemRegistered { .. }
        )
    });
    let webview2_bundled = !webview2_system
        && artifacts
            .iter()
            .any(|row| row.id == "webview2-runtime" && row.state == DependencyState::Satisfied);
    Ok(DependencyReport {
        schema_version: catalog.schema_version,
        profile,
        core_ready: blockers.is_empty(),
        selected_profile_ready: artifacts
            .iter()
            .all(|row| !row.selected || row.state == DependencyState::Satisfied),
        cpu_sovits_required_files_ready: ["sovits-runtime-cpu", "sovits-weights"].iter()
            .all(|id| cpu_files.get(id) == Some(&true)),
        offline_core_closure: false,
        offline_core_gaps: vec![
            if webview2_system {
                "webview2_system_registered_runtime_not_bundled"
            } else if webview2_bundled {
                "webview2_fixed_runtime_execution_not_validated"
            } else {
                "webview2_offline_runtime_not_bundled_or_validated"
            }
            .into(),
            "clean_windows_loader_closure_not_tested".into(),
        ],
        blockers,
        artifacts,
        files_hashed: checker.cache.len() as u64,
        bytes_hashed: checker.bytes_hashed,
        automatic_download: false,
        automatic_install: false,
        offline_import_supported: false,
        inference_tested: false,
    })
}

fn from_release(file: &ReleaseFile) -> FileLock {
    FileLock {
        path: file.path.clone(),
        size_bytes: file.size_bytes,
        sha256: file.sha256.clone(),
    }
}

#[cfg(test)]
mod tests;
