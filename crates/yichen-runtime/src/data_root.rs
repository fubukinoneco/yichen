use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static PROBE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataRootLocation {
    PortableAdjacent,
    ExplicitExternal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataDirectory {
    System,
    Identities,
    Workspaces,
    Postgres,
    Servers,
    BeichenSidecar,
    LlmWorkbenchSidecar,
    Transfers,
    ModuleStaging,
    Backups,
    Logs,
}

impl DataDirectory {
    #[must_use]
    pub const fn relative_path(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Identities => "identities",
            Self::Workspaces => "workspaces",
            Self::Postgres => "postgres",
            Self::Servers => "servers",
            Self::BeichenSidecar => "sidecars/beichen",
            Self::LlmWorkbenchSidecar => "sidecars/llm-workbench",
            Self::Transfers => "transfers",
            Self::ModuleStaging => "module-staging",
            Self::Backups => "backups",
            Self::Logs => "logs",
        }
    }
}

const DATA_DIRECTORIES: [DataDirectory; 11] = [
    DataDirectory::System,
    DataDirectory::Identities,
    DataDirectory::Workspaces,
    DataDirectory::Postgres,
    DataDirectory::Servers,
    DataDirectory::BeichenSidecar,
    DataDirectory::LlmWorkbenchSidecar,
    DataDirectory::Transfers,
    DataDirectory::ModuleStaging,
    DataDirectory::Backups,
    DataDirectory::Logs,
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataRootLayout {
    program_root: PathBuf,
    data_root: PathBuf,
    location: DataRootLocation,
}

impl DataRootLayout {
    pub fn initialize(
        executable_path: &Path,
        explicit_data_root: Option<&Path>,
    ) -> Result<Self, DataRootError> {
        let layout = Self::resolve(executable_path, explicit_data_root)?;
        layout.materialize()?;
        Ok(layout)
    }

    pub fn resolve(
        executable_path: &Path,
        explicit_data_root: Option<&Path>,
    ) -> Result<Self, DataRootError> {
        let executable = executable_path
            .canonicalize()
            .map_err(|error| DataRootError::io(DataRootErrorKind::ExecutableUnavailable, error))?;
        if !executable.is_file() {
            return Err(DataRootError::new(DataRootErrorKind::ExecutableUnavailable));
        }
        let program_root = executable
            .parent()
            .ok_or_else(|| DataRootError::new(DataRootErrorKind::ExecutableUnavailable))?
            .to_path_buf();

        let (requested_data_root, location) = match explicit_data_root {
            Some(path) => {
                validate_absolute_clean_path(path)?;
                (path.to_path_buf(), DataRootLocation::ExplicitExternal)
            }
            None => (
                program_root.join("data"),
                DataRootLocation::PortableAdjacent,
            ),
        };

        fs::create_dir_all(&requested_data_root)
            .map_err(|error| DataRootError::io(DataRootErrorKind::DataRootUnavailable, error))?;
        let data_root = requested_data_root
            .canonicalize()
            .map_err(|error| DataRootError::io(DataRootErrorKind::DataRootUnavailable, error))?;
        if !data_root.is_dir() || data_root == program_root {
            return Err(DataRootError::new(DataRootErrorKind::DataRootUnavailable));
        }

        Ok(Self {
            program_root,
            data_root,
            location,
        })
    }

    pub fn materialize(&self) -> Result<(), DataRootError> {
        verify_directory_writable(&self.data_root)?;
        for directory in DATA_DIRECTORIES {
            fs::create_dir_all(self.data_root.join(directory.relative_path())).map_err(
                |error| DataRootError::io(DataRootErrorKind::DataRootUnavailable, error),
            )?;
        }
        Ok(())
    }

    #[must_use]
    pub fn program_root(&self) -> &Path {
        &self.program_root
    }

    #[must_use]
    pub fn data_root(&self) -> &Path {
        &self.data_root
    }

    #[must_use]
    pub const fn location(&self) -> DataRootLocation {
        self.location
    }

    #[must_use]
    pub fn directory(&self, directory: DataDirectory) -> PathBuf {
        self.data_root.join(directory.relative_path())
    }

    #[must_use]
    pub fn may_replace_during_program_update(&self, candidate: &Path) -> bool {
        let Ok(candidate) = normalize_from_existing_ancestor(candidate) else {
            return false;
        };
        candidate.starts_with(&self.program_root) && !candidate.starts_with(&self.data_root)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MigrationStrategy {
    CopyVerifyThenSwitch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataRootMigrationPlan {
    pub source: PathBuf,
    pub target: PathBuf,
    pub strategy: MigrationStrategy,
    pub remove_source_after_switch: bool,
}

impl DataRootMigrationPlan {
    pub fn prepare(layout: &DataRootLayout, target: &Path) -> Result<Self, DataRootError> {
        validate_absolute_clean_path(target)?;
        let target = normalize_migration_target(target)?;
        let source = layout.data_root().to_path_buf();

        if target == source || target.starts_with(&source) || source.starts_with(&target) {
            return Err(DataRootError::new(DataRootErrorKind::MigrationOverlap));
        }
        if target.exists()
            && target
                .read_dir()
                .map_err(|error| {
                    DataRootError::io(DataRootErrorKind::MigrationTargetUnavailable, error)
                })?
                .next()
                .is_some()
        {
            return Err(DataRootError::new(
                DataRootErrorKind::MigrationTargetNotEmpty,
            ));
        }

        let writable_parent = if target.exists() {
            target.as_path()
        } else {
            target
                .parent()
                .ok_or_else(|| DataRootError::new(DataRootErrorKind::MigrationTargetUnavailable))?
        };
        verify_directory_writable(writable_parent)?;

        Ok(Self {
            source,
            target,
            strategy: MigrationStrategy::CopyVerifyThenSwitch,
            remove_source_after_switch: false,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataRootErrorKind {
    ExecutableUnavailable,
    PathMustBeAbsolute,
    PathContainsParentTraversal,
    DataRootUnavailable,
    DataRootNotWritable,
    MigrationOverlap,
    MigrationTargetUnavailable,
    MigrationTargetNotEmpty,
}

#[derive(Debug)]
pub struct DataRootError {
    kind: DataRootErrorKind,
    io_kind: Option<std::io::ErrorKind>,
}

impl DataRootError {
    const fn new(kind: DataRootErrorKind) -> Self {
        Self {
            kind,
            io_kind: None,
        }
    }

    fn io(kind: DataRootErrorKind, error: std::io::Error) -> Self {
        Self {
            kind,
            io_kind: Some(error.kind()),
        }
    }

    #[must_use]
    pub const fn kind(&self) -> DataRootErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn io_kind(&self) -> Option<std::io::ErrorKind> {
        self.io_kind
    }
}

impl std::fmt::Display for DataRootError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self.kind {
            DataRootErrorKind::ExecutableUnavailable => "executable path is unavailable",
            DataRootErrorKind::PathMustBeAbsolute => "data root path must be absolute",
            DataRootErrorKind::PathContainsParentTraversal => {
                "data root path contains parent traversal"
            }
            DataRootErrorKind::DataRootUnavailable => "data root is unavailable",
            DataRootErrorKind::DataRootNotWritable => "data root is not writable",
            DataRootErrorKind::MigrationOverlap => "data root migration paths overlap",
            DataRootErrorKind::MigrationTargetUnavailable => {
                "data root migration target is unavailable"
            }
            DataRootErrorKind::MigrationTargetNotEmpty => "data root migration target is not empty",
        })
    }
}

impl std::error::Error for DataRootError {}

fn validate_absolute_clean_path(path: &Path) -> Result<(), DataRootError> {
    if !path.is_absolute() {
        return Err(DataRootError::new(DataRootErrorKind::PathMustBeAbsolute));
    }
    if path
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(DataRootError::new(
            DataRootErrorKind::PathContainsParentTraversal,
        ));
    }
    Ok(())
}

fn normalize_migration_target(target: &Path) -> Result<PathBuf, DataRootError> {
    if target.exists() {
        if !target.is_dir() {
            return Err(DataRootError::new(
                DataRootErrorKind::MigrationTargetUnavailable,
            ));
        }
        target.canonicalize().map_err(|error| {
            DataRootError::io(DataRootErrorKind::MigrationTargetUnavailable, error)
        })
    } else {
        let parent = target
            .parent()
            .ok_or_else(|| DataRootError::new(DataRootErrorKind::MigrationTargetUnavailable))?;
        let parent = parent.canonicalize().map_err(|error| {
            DataRootError::io(DataRootErrorKind::MigrationTargetUnavailable, error)
        })?;
        let name = target
            .file_name()
            .ok_or_else(|| DataRootError::new(DataRootErrorKind::MigrationTargetUnavailable))?;
        Ok(parent.join(name))
    }
}

fn normalize_from_existing_ancestor(path: &Path) -> Result<PathBuf, std::io::Error> {
    if path.exists() {
        return path.canonicalize();
    }

    let mut missing_parts = Vec::new();
    let mut ancestor = path;
    while !ancestor.exists() {
        let name = ancestor.file_name().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "path has no existing ancestor",
            )
        })?;
        missing_parts.push(name.to_os_string());
        ancestor = ancestor.parent().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "path has no existing ancestor",
            )
        })?;
    }

    let mut normalized = ancestor.canonicalize()?;
    for part in missing_parts.into_iter().rev() {
        normalized.push(part);
    }
    Ok(normalized)
}

fn verify_directory_writable(directory: &Path) -> Result<(), DataRootError> {
    if !directory.is_dir() {
        return Err(DataRootError::new(DataRootErrorKind::DataRootNotWritable));
    }
    for _ in 0..8 {
        let sequence = PROBE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let probe = directory.join(format!(
            ".yichen-write-probe-{}-{sequence}",
            std::process::id()
        ));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&probe) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(DataRootError::io(
                    DataRootErrorKind::DataRootNotWritable,
                    error,
                ));
            }
        };
        let result = file
            .write_all(b"yichen-data-root-probe")
            .and_then(|()| file.sync_data());
        drop(file);
        let cleanup_result = fs::remove_file(&probe);
        if let Err(error) = result {
            return Err(DataRootError::io(
                DataRootErrorKind::DataRootNotWritable,
                error,
            ));
        }
        cleanup_result
            .map_err(|error| DataRootError::io(DataRootErrorKind::DataRootNotWritable, error))?;
        return Ok(());
    }
    Err(DataRootError::new(DataRootErrorKind::DataRootNotWritable))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "yichen-data-root-test-{}-{sequence}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create test directory");
            Self(path)
        }

        fn executable(&self) -> PathBuf {
            let path = self.0.join("release/yichen.exe");
            fs::create_dir_all(path.parent().expect("release parent"))
                .expect("create release directory");
            fs::write(&path, b"test executable").expect("write executable fixture");
            path
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove test directory");
        }
    }

    #[test]
    fn portable_root_is_resolved_from_executable_not_current_directory() {
        let fixture = TestDirectory::new();
        let executable = fixture.executable();
        let layout = DataRootLayout::initialize(&executable, None).expect("initialize layout");

        assert_eq!(layout.location(), DataRootLocation::PortableAdjacent);
        assert_eq!(
            layout.data_root(),
            executable
                .parent()
                .expect("parent")
                .canonicalize()
                .expect("canonical release")
                .join("data")
        );
        for directory in DATA_DIRECTORIES {
            assert!(layout.directory(directory).is_dir());
        }
    }

    #[test]
    fn explicit_root_must_be_absolute() {
        let fixture = TestDirectory::new();
        let error =
            DataRootLayout::initialize(&fixture.executable(), Some(Path::new("relative/data")))
                .expect_err("relative path must fail");

        assert_eq!(error.kind(), DataRootErrorKind::PathMustBeAbsolute);
    }

    #[test]
    fn update_boundary_never_selects_portable_data_files() {
        let fixture = TestDirectory::new();
        let executable = fixture.executable();
        let layout = DataRootLayout::initialize(&executable, None).expect("initialize layout");

        assert!(layout.may_replace_during_program_update(&executable));
        assert!(
            !layout.may_replace_during_program_update(
                &layout
                    .directory(DataDirectory::System)
                    .join("settings.json")
            )
        );
        assert!(!layout.may_replace_during_program_update(&fixture.0.join("outside.txt")));
    }

    #[test]
    fn migration_rejects_non_empty_or_overlapping_targets() {
        let fixture = TestDirectory::new();
        let layout =
            DataRootLayout::initialize(&fixture.executable(), None).expect("initialize layout");
        let nested = layout.data_root().join("nested");
        let overlap =
            DataRootMigrationPlan::prepare(&layout, &nested).expect_err("nested target must fail");
        assert_eq!(overlap.kind(), DataRootErrorKind::MigrationOverlap);

        let non_empty = fixture.0.join("existing-data");
        fs::create_dir_all(&non_empty).expect("create migration target");
        fs::write(non_empty.join("foreign.txt"), b"foreign").expect("write foreign file");
        let occupied = DataRootMigrationPlan::prepare(&layout, &non_empty)
            .expect_err("non-empty target must fail");
        assert_eq!(occupied.kind(), DataRootErrorKind::MigrationTargetNotEmpty);
    }

    #[test]
    fn migration_plan_is_copy_verify_switch_and_keeps_source() {
        let fixture = TestDirectory::new();
        let layout =
            DataRootLayout::initialize(&fixture.executable(), None).expect("initialize layout");
        let target = fixture.0.join("external-data");
        let plan = DataRootMigrationPlan::prepare(&layout, &target).expect("prepare migration");

        assert_eq!(plan.strategy, MigrationStrategy::CopyVerifyThenSwitch);
        assert!(!plan.remove_source_after_switch);
        assert!(!target.exists());
    }
}
