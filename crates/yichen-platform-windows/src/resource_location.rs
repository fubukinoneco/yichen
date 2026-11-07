use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use yichen_contracts::FileReferenceKind;
use yichen_resource::{LocalResourceLocationOpener, ResourceAccessError, ResourceAccessErrorKind};

#[derive(Default)]
pub struct WindowsResourceLocationOpener;

impl WindowsResourceLocationOpener {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Opens an existing directory without selecting one of its children.
    pub fn open_directory(&self, path: &Path) -> Result<(), ResourceAccessError> {
        self.launch(
            path,
            FileReferenceKind::Directory,
            ExplorerOpenMode::OpenDirectory,
        )
    }

    /// Opens the target's parent directory and selects the target in Explorer.
    pub fn select_target(
        &self,
        path: &Path,
        kind: FileReferenceKind,
    ) -> Result<(), ResourceAccessError> {
        self.launch(path, kind, ExplorerOpenMode::SelectTarget)
    }

    fn launch(
        &self,
        path: &Path,
        kind: FileReferenceKind,
        mode: ExplorerOpenMode,
    ) -> Result<(), ResourceAccessError> {
        let spec = launch_spec(path, kind, mode)?;
        let executable = explorer_executable()?;
        Command::new(executable)
            .args(&spec.arguments)
            .spawn()
            .map(|_| ())
            .map_err(|_| ResourceAccessError::new(ResourceAccessErrorKind::LaunchFailed))
    }
}

impl LocalResourceLocationOpener for WindowsResourceLocationOpener {
    fn open_location(
        &self,
        path: &Path,
        kind: FileReferenceKind,
    ) -> Result<(), ResourceAccessError> {
        match kind {
            FileReferenceKind::File => self.select_target(path, kind),
            FileReferenceKind::Directory => self.open_directory(path),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExplorerOpenMode {
    OpenDirectory,
    SelectTarget,
}

struct ExplorerLaunchSpec {
    arguments: Vec<OsString>,
}

fn launch_spec(
    path: &Path,
    kind: FileReferenceKind,
    mode: ExplorerOpenMode,
) -> Result<ExplorerLaunchSpec, ResourceAccessError> {
    if mode == ExplorerOpenMode::OpenDirectory && kind != FileReferenceKind::Directory {
        return Err(ResourceAccessError::new(
            ResourceAccessErrorKind::LocalLocationUnavailable,
        ));
    }
    let canonical = canonical_existing_target(path, kind)?;
    let target = explorer_compatible_path(&canonical)?;
    let arguments = match mode {
        ExplorerOpenMode::OpenDirectory => vec![target],
        ExplorerOpenMode::SelectTarget => vec![select_argument(&target)],
    };
    Ok(ExplorerLaunchSpec { arguments })
}

fn canonical_existing_target(
    path: &Path,
    kind: FileReferenceKind,
) -> Result<PathBuf, ResourceAccessError> {
    if !path.is_absolute() {
        return Err(ResourceAccessError::new(
            ResourceAccessErrorKind::LocalLocationUnavailable,
        ));
    }
    let canonical = fs::canonicalize(path)
        .map_err(|_| ResourceAccessError::new(ResourceAccessErrorKind::LocalLocationUnavailable))?;
    if (kind == FileReferenceKind::File && !canonical.is_file())
        || (kind == FileReferenceKind::Directory && !canonical.is_dir())
    {
        return Err(ResourceAccessError::new(
            ResourceAccessErrorKind::LocalLocationUnavailable,
        ));
    }
    Ok(canonical)
}

fn explorer_executable() -> Result<PathBuf, ResourceAccessError> {
    let system_root = env::var_os("SystemRoot")
        .ok_or_else(|| ResourceAccessError::new(ResourceAccessErrorKind::LaunchFailed))?;
    resolve_explorer_executable(Path::new(&system_root))
}

fn resolve_explorer_executable(system_root: &Path) -> Result<PathBuf, ResourceAccessError> {
    if !system_root.is_absolute() {
        return Err(ResourceAccessError::new(
            ResourceAccessErrorKind::LaunchFailed,
        ));
    }
    let canonical_root = fs::canonicalize(system_root)
        .map_err(|_| ResourceAccessError::new(ResourceAccessErrorKind::LaunchFailed))?;
    if !canonical_root.is_dir() {
        return Err(ResourceAccessError::new(
            ResourceAccessErrorKind::LaunchFailed,
        ));
    }

    let candidate = system_root.join("explorer.exe");
    let canonical_executable = fs::canonicalize(&candidate)
        .map_err(|_| ResourceAccessError::new(ResourceAccessErrorKind::LaunchFailed))?;
    if !canonical_executable.is_file()
        || !has_expected_explorer_parent(&canonical_root, &canonical_executable)
    {
        return Err(ResourceAccessError::new(
            ResourceAccessErrorKind::LaunchFailed,
        ));
    }
    Ok(canonical_executable)
}

fn has_expected_explorer_parent(system_root: &Path, executable: &Path) -> bool {
    executable.parent() == Some(system_root)
        && executable.file_name() == Some(OsStr::new("explorer.exe"))
}

fn explorer_compatible_path(path: &Path) -> Result<OsString, ResourceAccessError> {
    const BACKSLASH: u16 = b'\\' as u16;
    const VERBATIM_PREFIX: [u16; 4] = [BACKSLASH, BACKSLASH, b'?' as u16, BACKSLASH];
    const VERBATIM_UNC_PREFIX: [u16; 8] = [
        BACKSLASH,
        BACKSLASH,
        b'?' as u16,
        BACKSLASH,
        b'U' as u16,
        b'N' as u16,
        b'C' as u16,
        BACKSLASH,
    ];

    let wide = path.as_os_str().encode_wide().collect::<Vec<_>>();
    let normalized = if wide.starts_with(&VERBATIM_UNC_PREFIX) {
        let mut normalized = Vec::with_capacity(wide.len().saturating_sub(6));
        normalized.extend_from_slice(&[BACKSLASH, BACKSLASH]);
        normalized.extend_from_slice(&wide[VERBATIM_UNC_PREFIX.len()..]);
        normalized
    } else if wide.starts_with(&VERBATIM_PREFIX) {
        let dos_path = &wide[VERBATIM_PREFIX.len()..];
        if dos_path.len() < 3
            || !((b'A' as u16..=b'Z' as u16).contains(&dos_path[0])
                || (b'a' as u16..=b'z' as u16).contains(&dos_path[0]))
            || dos_path[1] != b':' as u16
            || dos_path[2] != BACKSLASH
        {
            return Err(ResourceAccessError::new(
                ResourceAccessErrorKind::LocalLocationUnavailable,
            ));
        }
        dos_path.to_vec()
    } else {
        wide
    };
    let normalized = OsString::from_wide(&normalized);
    if !Path::new(&normalized).is_absolute() {
        return Err(ResourceAccessError::new(
            ResourceAccessErrorKind::LocalLocationUnavailable,
        ));
    }
    Ok(normalized)
}

fn select_argument(target: &OsStr) -> OsString {
    let mut argument = OsString::from("/select,");
    argument.push(target);
    argument
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static SEQUENCE: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn file_launch_selects_the_existing_file_without_a_shell() {
        let root = std::env::temp_dir().join(format!(
            "yichen-explorer-spec-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("root");
        let file = root.join("paper.pdf");
        fs::write(&file, b"pdf").expect("file");
        let spec = launch_spec(
            &file,
            FileReferenceKind::File,
            ExplorerOpenMode::SelectTarget,
        )
        .expect("spec");
        let canonical = fs::canonicalize(&file).expect("canonical file");
        let target = explorer_compatible_path(&canonical).expect("target");
        assert_eq!(spec.arguments, vec![select_argument(&target)]);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn directory_launch_opens_the_existing_directory_without_selecting_it() {
        let root = std::env::temp_dir().join(format!(
            "yichen-explorer-spec-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("root");
        let spec = launch_spec(
            &root,
            FileReferenceKind::Directory,
            ExplorerOpenMode::OpenDirectory,
        )
        .expect("spec");
        let canonical = fs::canonicalize(&root).expect("canonical directory");
        let target = explorer_compatible_path(&canonical).expect("target");
        assert_eq!(spec.arguments, vec![target]);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn directory_target_launch_selects_the_existing_directory() {
        let root = std::env::temp_dir().join(format!(
            "yichen-explorer-spec-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let directory = root.join("artbooks");
        fs::create_dir_all(&directory).expect("directory");
        let spec = launch_spec(
            &directory,
            FileReferenceKind::Directory,
            ExplorerOpenMode::SelectTarget,
        )
        .expect("spec");
        let canonical = fs::canonicalize(&directory).expect("canonical directory");
        let target = explorer_compatible_path(&canonical).expect("target");
        assert_eq!(spec.arguments, vec![select_argument(&target)]);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn explorer_executable_requires_an_absolute_existing_system_root() {
        assert!(resolve_explorer_executable(Path::new("Windows")).is_err());

        let root = std::env::temp_dir().join(format!(
            "yichen-explorer-root-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("root");
        let executable = root.join("explorer.exe");
        fs::write(&executable, b"test executable").expect("executable");
        let resolved = resolve_explorer_executable(&root).expect("resolved executable");
        assert_eq!(
            resolved,
            fs::canonicalize(executable).expect("canonical executable")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn explorer_parent_check_rejects_a_different_directory_or_file_name() {
        let root = Path::new(r"C:\Windows");
        assert!(has_expected_explorer_parent(
            root,
            Path::new(r"C:\Windows\explorer.exe")
        ));
        assert!(!has_expected_explorer_parent(
            root,
            Path::new(r"C:\Other\explorer.exe")
        ));
        assert!(!has_expected_explorer_parent(
            root,
            Path::new(r"C:\Windows\other.exe")
        ));
    }

    #[test]
    fn verbatim_drive_path_becomes_dos_path_without_losing_wide_units() {
        let suffix = [
            0x8d44,
            0x6599,
            b'.' as u16,
            b't' as u16,
            b'x' as u16,
            b't' as u16,
        ];
        let input = path_with_wide_suffix(r"\\?\C:\folder, with space\", &suffix);
        let expected = path_with_wide_suffix(r"C:\folder, with space\", &suffix);
        let normalized = explorer_compatible_path(&input).expect("normalized");
        assert_eq!(
            normalized.encode_wide().collect::<Vec<_>>(),
            expected.as_os_str().encode_wide().collect::<Vec<_>>()
        );
        let argument = select_argument(&normalized);
        let mut expected_argument = OsString::from("/select,");
        expected_argument.push(expected.as_os_str());
        assert_eq!(argument, expected_argument);
    }

    #[test]
    fn verbatim_unc_path_becomes_standard_unc_path() {
        let normalized =
            explorer_compatible_path(Path::new(r"\\?\UNC\server\share\folder, with space"))
                .expect("normalized");
        assert_eq!(
            normalized,
            OsString::from(r"\\server\share\folder, with space")
        );
    }

    #[test]
    fn unsupported_verbatim_path_is_rejected() {
        assert!(explorer_compatible_path(Path::new(r"\\?\Volume{1234}\folder")).is_err());
    }

    fn path_with_wide_suffix(prefix: &str, suffix: &[u16]) -> PathBuf {
        let mut wide = prefix.encode_utf16().collect::<Vec<_>>();
        wide.extend_from_slice(suffix);
        PathBuf::from(OsString::from_wide(&wide))
    }
}
