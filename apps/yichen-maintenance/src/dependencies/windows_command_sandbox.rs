use super::*;
use std::sync::OnceLock;

pub(super) const ID: &str = "windows-command-sandbox";
const SLOT: &str = "runtime/windows-command-sandbox";
const SOURCE: &str = "runtime/windows-command-sandbox/source.json";
const PIN: &[u8] = include_bytes!("../../../../architecture/windows_command_sandbox_runtime.json");
pub(super) const TOOLS_ID: &str = "windows-command-tools";
const TOOLS_SLOT: &str = "runtime/windows-command-tools";
const TOOLS_PIN: &[u8] = include_bytes!("../../../../architecture/windows_command_tools_runtime.json");
pub(super) const JAVA_ID: &str = "windows-command-java";
const JAVA_SLOT: &str = "runtime/windows-command-java";
const JAVA_PIN: &[u8] = include_bytes!("../../../../architecture/windows_command_java_runtime.json");

#[derive(Deserialize)]
struct ToolsPin {
    version: String,
    archive_url: String,
    archive: FileLock,
}

#[derive(Deserialize)]
struct JavaPin {
    #[serde(flatten)]
    download: ToolsPin,
    source_archive_url: String,
}

fn java_reference() -> Option<&'static JavaPin> {
    static PINNED: OnceLock<Option<JavaPin>> = OnceLock::new();
    PINNED.get_or_init(|| serde_json::from_slice(JAVA_PIN).ok()).as_ref()
}

pub(super) fn java_owned_path(path: &str) -> bool {
    let folded = path.to_ascii_lowercase();
    let (parent, name) = folded.rsplit_once('/').unwrap_or(("", &folded));
    folded == JAVA_SLOT || parent.split('/').any(|part| part == JAVA_ID)
        || java_reference().and_then(|pin| pin.download.archive.path.rsplit_once('/'))
            .is_some_and(|(_, archive)| name.eq_ignore_ascii_case(archive))
}

pub(super) fn java_owned_file(path: &str, sha256: &str) -> bool {
    java_owned_path(path) || java_reference().is_some_and(|pin| pin.download.archive.sha256 == sha256)
}

fn tools_reference() -> Option<&'static ToolsPin> {
    static PINNED: OnceLock<Option<ToolsPin>> = OnceLock::new();
    PINNED.get_or_init(|| serde_json::from_slice(TOOLS_PIN).ok()).as_ref()
}

pub(super) fn tools_owned_path(path: &str) -> bool {
    let folded = path.to_ascii_lowercase();
    let (parent, name) = folded.rsplit_once('/').unwrap_or(("", &folded));
    folded == TOOLS_SLOT || parent.split('/').any(|part| part == TOOLS_ID)
        || tools_reference().and_then(|pin| pin.archive.path.rsplit_once('/')).is_some_and(|(_, archive)| name == archive)
}

pub(super) fn valid_tools(artifact: &DependencyArtifact) -> bool {
    let Some(reference) = tools_reference() else { return false; };
    valid_tool_archive(artifact, reference)
        && artifact.depends_on == [ID, "data-chart-runtime"]
        && artifact.source_urls == [reference.archive_url.clone(), format!("{}.spdx.json", reference.archive_url)]
}

pub(super) fn valid_java(artifact: &DependencyArtifact) -> bool {
    let Some(reference) = java_reference() else { return false; };
    valid_tool_archive(artifact, &reference.download)
        && artifact.depends_on == [TOOLS_ID]
        && artifact.source_urls == [reference.download.archive_url.clone(),
            format!("{}.sha256.txt", reference.download.archive_url), reference.source_archive_url.clone()]
}

fn valid_tool_archive(artifact: &DependencyArtifact, reference: &ToolsPin) -> bool {
    let DependencyProbe::LockedFiles { files, required_paths } = &artifact.probe else { return false; };
    artifact.kind == ArtifactKind::OptionalRuntime
        && artifact.startup_required == Some(false)
        && artifact.packaging_preference == "must_bundle"
        && artifact.redistribution == "blocked"
        && artifact.license.is_none()
        && artifact.profiles == [DependencyProfile::Cpu, DependencyProfile::GpuFp32, DependencyProfile::GpuFp16]
        && artifact.version.as_deref() == Some(reference.version.as_str())
        && artifact.archive_sha256.as_deref() == Some(reference.archive.sha256.as_str())
        && artifact.compressed_size_bytes == Some(reference.archive.size_bytes)
        && artifact.installed_size_bytes == Some(reference.archive.size_bytes)
        && files.as_slice() == std::slice::from_ref(&reference.archive)
        && required_paths.as_slice() == std::slice::from_ref(&reference.archive.path)
}

#[derive(Deserialize)]
struct Archive {
    url: String,
    size_bytes: u64,
    sha256: String,
}

#[derive(Deserialize)]
struct Codex {
    version: String,
    archive: Archive,
}

#[derive(Deserialize)]
struct SourcePin {
    codex: Codex,
    program_files: Vec<FileLock>,
    notice_urls: BTreeMap<String, String>,
}

struct Reference {
    codex: Codex,
    source_urls: Vec<String>,
    files: Vec<FileLock>,
    required_paths: Vec<String>,
    installed: u64,
}

fn reference() -> Option<&'static Reference> {
    static PINNED: OnceLock<Option<Reference>> = OnceLock::new();
    PINNED.get_or_init(|| {
        let SourcePin { codex, mut program_files, notice_urls } = serde_json::from_slice(PIN).ok()?;
        if program_files.first()?.path != format!("{SLOT}/codex-app-server.exe") {
            return None;
        }
        let mut source_urls = vec![codex.archive.url.clone()];
        source_urls.extend(notice_urls.into_values());
        program_files.push(FileLock {
            path: SOURCE.into(),
            size_bytes: PIN.len() as u64,
            sha256: format!("{:x}", Sha256::digest(PIN)),
        });
        let required_paths = program_files.iter().map(|file| file.path.clone()).collect();
        let installed = program_files.iter().map(|file| file.size_bytes).sum();
        Some(Reference { codex, source_urls, files: program_files, required_paths, installed })
    }).as_ref()
}

pub(super) fn owned_path(path: &str) -> bool {
    let folded = path.to_ascii_lowercase();
    let (parent, basename) = folded.rsplit_once('/').unwrap_or(("", &folded));
    folded == SLOT || parent.split('/').any(|part| part == ID)
        || matches!(basename, "codex-app-server.exe" | "codex-app-server-x86_64-pc-windows-msvc.exe")
}

pub(super) fn valid(artifact: &DependencyArtifact) -> bool {
    let Some(reference) = reference() else { return false; };
    let DependencyProbe::LockedFiles { files, required_paths } = &artifact.probe else { return false; };
    artifact.kind == ArtifactKind::OptionalRuntime
        && artifact.startup_required == Some(false)
        && artifact.packaging_preference == "must_bundle"
        && artifact.redistribution == "blocked"
        && artifact.license.is_none()
        && artifact.depends_on.is_empty()
        && artifact.profiles == [DependencyProfile::Cpu, DependencyProfile::GpuFp32, DependencyProfile::GpuFp16]
        && artifact.version.as_deref() == Some(reference.codex.version.as_str())
        && artifact.archive_sha256.as_deref() == Some(reference.codex.archive.sha256.as_str())
        && artifact.compressed_size_bytes == Some(reference.codex.archive.size_bytes)
        && artifact.installed_size_bytes == Some(reference.installed)
        && artifact.source_urls == reference.source_urls
        && files == &reference.files
        && required_paths == &reference.required_paths
}

pub(super) fn inventory_state(release: &PortableRelease, inventory: &BTreeMap<&str, &ReleaseFile>,
                              files: &[FileLock]) -> DependencyState {
    bound_inventory(release, inventory, files, SLOT, owned_path)
}

pub(super) fn tools_inventory_state(release: &PortableRelease, inventory: &BTreeMap<&str, &ReleaseFile>,
                                    files: &[FileLock]) -> DependencyState {
    bound_inventory(release, inventory, files, TOOLS_SLOT, tools_owned_path)
}

pub(super) fn java_inventory_state(release: &PortableRelease, inventory: &BTreeMap<&str, &ReleaseFile>,
                                   files: &[FileLock]) -> DependencyState {
    if release.schema_version != 2 || release.distribution != "portable-release"
        || release.package_profile.as_deref() != Some("internal")
        || release.release_channel.as_deref() != Some("internal")
    {
        return DependencyState::IntegrityError;
    }
    bound_inventory(release, inventory, files, JAVA_SLOT, java_owned_path)
}

fn bound_inventory(release: &PortableRelease, inventory: &BTreeMap<&str, &ReleaseFile>,
                   files: &[FileLock], slot: &str, owns: fn(&str) -> bool) -> DependencyState {
    if files.iter().any(|file| !inventory.contains_key(file.path.as_str())) {
        return DependencyState::Missing;
    }
    let digest = &files[0].sha256; // validate() already checked these against the built-in pin.
    if release.runtime_directories.iter().filter(|path| owns(path)).map(String::as_str).collect::<Vec<_>>() != [slot]
        || inventory.values().filter(|row| owns(&row.path) || &row.sha256 == digest).count() != files.len()
        || files.iter().any(|file| inventory.get(file.path.as_str()).is_some_and(|row|
            file.size_bytes != row.size_bytes || file.sha256 != row.sha256))
    {
        return DependencyState::IntegrityError;
    }
    DependencyState::Satisfied
}

#[cfg(test)]
pub(super) fn fixture_tools_artifact() -> DependencyArtifact {
    let reference = tools_reference().unwrap();
    DependencyArtifact {
        id: TOOLS_ID.into(), kind: ArtifactKind::OptionalRuntime,
        profiles: vec![DependencyProfile::Cpu, DependencyProfile::GpuFp32, DependencyProfile::GpuFp16],
        version: Some(reference.version.clone()), license: None, redistribution: "blocked".into(),
        compressed_size_bytes: Some(reference.archive.size_bytes),
        archive_sha256: Some(reference.archive.sha256.clone()), installed_size_bytes: Some(reference.archive.size_bytes),
        packaging_preference: "must_bundle".into(), startup_required: Some(false),
        source_urls: vec![reference.archive_url.clone(), format!("{}.spdx.json", reference.archive_url)],
        guidance: vec![], depends_on: vec![ID.into(), "data-chart-runtime".into()],
        probe: DependencyProbe::LockedFiles { files: vec![reference.archive.clone()], required_paths: vec![reference.archive.path.clone()] },
    }
}

#[cfg(test)]
pub(super) fn fixture_java_artifact() -> DependencyArtifact {
    let reference = java_reference().unwrap();
    let download = &reference.download;
    let mut artifact = fixture_tools_artifact();
    artifact.id = JAVA_ID.into();
    artifact.version = Some(download.version.clone());
    artifact.archive_sha256 = Some(download.archive.sha256.clone());
    artifact.compressed_size_bytes = Some(download.archive.size_bytes);
    artifact.installed_size_bytes = Some(download.archive.size_bytes);
    artifact.source_urls = vec![download.archive_url.clone(), format!("{}.sha256.txt", download.archive_url),
                                reference.source_archive_url.clone()];
    artifact.depends_on = vec![TOOLS_ID.into()];
    artifact.probe = DependencyProbe::LockedFiles {
        files: vec![download.archive.clone()], required_paths: vec![download.archive.path.clone()],
    };
    artifact
}

#[cfg(test)]
pub(super) fn fixture_artifact() -> DependencyArtifact {
    let reference = reference().unwrap();
    DependencyArtifact {
        id: ID.into(), kind: ArtifactKind::OptionalRuntime,
        profiles: vec![DependencyProfile::Cpu, DependencyProfile::GpuFp32, DependencyProfile::GpuFp16],
        version: Some(reference.codex.version.clone()), license: None, redistribution: "blocked".into(),
        compressed_size_bytes: Some(reference.codex.archive.size_bytes),
        archive_sha256: Some(reference.codex.archive.sha256.clone()), installed_size_bytes: Some(reference.installed),
        packaging_preference: "must_bundle".into(), startup_required: Some(false),
        source_urls: reference.source_urls.clone(), guidance: vec![], depends_on: vec![],
        probe: DependencyProbe::LockedFiles { files: reference.files.clone(), required_paths: reference.required_paths.clone() },
    }
}
