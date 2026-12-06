use super::*;
use std::sync::OnceLock;

pub(super) const ID: &str = "windows-powershell";
const SLOT: &str = "runtime/powershell";
const PIN: &[u8] = include_bytes!("../../../../architecture/windows_powershell_runtime.json");

#[derive(Deserialize)]
struct Reference {
    version: String,
    license: String,
    archive_url: String,
    archive: FileLock,
}

fn reference() -> Option<&'static Reference> {
    static PINNED: OnceLock<Option<Reference>> = OnceLock::new();
    PINNED.get_or_init(|| serde_json::from_slice(PIN).ok()).as_ref()
}

pub(super) fn owns(path: &str) -> bool {
    let folded = path.to_ascii_lowercase();
    folded == SLOT || within(&folded, SLOT)
        || reference().and_then(|pin| pin.archive.path.rsplit_once('/')).is_some_and(|(_, filename)|
            folded.rsplit('/').next().is_some_and(|name| name.eq_ignore_ascii_case(filename)))
}

pub(super) fn valid(artifact: &DependencyArtifact, schema: u32) -> bool {
    let Some(pin) = reference() else { return false; };
    let DependencyProbe::LockedFiles { files, required_paths } = &artifact.probe else { return false; };
    artifact.kind == ArtifactKind::OptionalRuntime
        && artifact.startup_required == (schema == 2).then_some(false)
        && artifact.packaging_preference == "must_bundle"
        && artifact.redistribution == "approved"
        && artifact.depends_on.is_empty()
        && artifact.profiles == [DependencyProfile::Cpu, DependencyProfile::GpuFp32, DependencyProfile::GpuFp16]
        && artifact.version.as_deref() == Some(pin.version.as_str())
        && artifact.license.as_deref() == Some(pin.license.as_str())
        && artifact.archive_sha256.as_deref() == Some(pin.archive.sha256.as_str())
        && artifact.compressed_size_bytes == Some(pin.archive.size_bytes)
        && artifact.installed_size_bytes == Some(pin.archive.size_bytes)
        && artifact.source_urls.as_slice() == std::slice::from_ref(&pin.archive_url)
        && files.as_slice() == std::slice::from_ref(&pin.archive)
        && required_paths.as_slice() == std::slice::from_ref(&pin.archive.path)
}

pub(super) fn inventory(release: &PortableRelease, inventory: &BTreeMap<&str, &ReleaseFile>,
                        files: &[FileLock]) -> DependencyState {
    // The catalog has already been checked against the official pin.
    let file = &files[0];
    if release.schema_version == 1 {
        return if release.runtime_directories.iter().any(|path| path == SLOT) {
            DependencyState::Satisfied // Legacy manifests do not have a sealed inventory.
        } else {
            DependencyState::IntegrityError
        };
    }
    let Some(row) = inventory.get(file.path.as_str()) else { return DependencyState::Missing; };
    if release.runtime_directories.iter().filter(|path| owns(path)).map(String::as_str).collect::<Vec<_>>() != [SLOT]
        || inventory.values().filter(|entry| owns(&entry.path) || entry.sha256 == file.sha256).count() != 1
        || row.size_bytes != file.size_bytes || row.sha256 != file.sha256
    {
        return DependencyState::IntegrityError;
    }
    DependencyState::Satisfied
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_pin_owns_one_runtime_slot_and_no_system_install() {
        let pin = reference().unwrap();
        assert_eq!(pin.archive.path, format!("{SLOT}/PowerShell-{}-win-x64.zip", pin.version));
        assert!(owns(SLOT));
        assert!(owns("RUNTIME/POWERSHELL/unexpected.dll"));
        assert!(owns(pin.archive.path.rsplit_once('/').unwrap().1));
        assert!(!owns("runtime/windows-command-tools"));
        assert!(!owns("runtime/PowerShellTools/pwsh.exe"));
    }
}
