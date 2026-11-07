use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::process_command::{hidden_command, path_for_process};

const EXPECTED_POSTGRES_VERSION: &str = "postgres (PostgreSQL) 17.10";
const EXPECTED_CLUSTER_MAJOR: &str = "17";
const MANAGED_CONFIG_MARKER: &str = "# yichen-managed-postgresql-v1";
const MANAGED_HBA_MARKER: &str = "# yichen-managed-pg-hba-v1";
const INTERNAL_USERNAME: &str = "yichen_runtime";
const STATUS_DLL_INIT_FAILED: u32 = 0xC000_0142;
const PROCESS_STDERR_TAIL_CHARS: usize = 4_096;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClusterState {
    Missing,
    Empty,
    Ready,
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClusterInitOutcome {
    Created,
    AlreadyReady,
}

/// A receipt for the direct initdb child after its output and exit were collected.
/// It says nothing about a process tree and contains no command or credential data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InitdbProcessExit {
    process_id: u32,
    exit_code: Option<i32>,
    successful: bool,
}

impl InitdbProcessExit {
    #[must_use]
    pub const fn process_id(self) -> u32 {
        self.process_id
    }

    #[must_use]
    pub const fn exit_code(self) -> Option<i32> {
        self.exit_code
    }

    #[must_use]
    pub const fn successful(self) -> bool {
        self.successful
    }
}

pub struct BootstrapCredential {
    username: String,
    secret: String,
}

impl BootstrapCredential {
    pub fn generate() -> Result<Self, PostgresRuntimeError> {
        let mut random = [0_u8; 32];
        getrandom::fill(&mut random)
            .map_err(|_| PostgresRuntimeError::new(PostgresRuntimeErrorKind::RandomUnavailable))?;
        let mut secret = String::with_capacity(random.len() * 2);
        for byte in random {
            use std::fmt::Write as _;
            write!(&mut secret, "{byte:02x}").map_err(|_| {
                PostgresRuntimeError::new(PostgresRuntimeErrorKind::RandomUnavailable)
            })?;
        }
        Ok(Self {
            username: INTERNAL_USERNAME.to_owned(),
            secret,
        })
    }

    pub fn from_secret(secret: impl Into<String>) -> Result<Self, PostgresRuntimeError> {
        let secret = secret.into();
        let valid = (32..=256).contains(&secret.len())
            && secret
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && byte != b'\'' && byte != b'"');
        if !valid {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::InvalidCredential,
            ));
        }
        Ok(Self {
            username: INTERNAL_USERNAME.to_owned(),
            secret,
        })
    }

    #[must_use]
    pub fn username(&self) -> &str {
        &self.username
    }

    #[must_use]
    pub fn expose_secret(&self) -> &str {
        &self.secret
    }
}

impl std::fmt::Debug for BootstrapCredential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BootstrapCredential")
            .field("username", &self.username)
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

pub struct PostgresClusterInitializer {
    runtime_root: PathBuf,
    cluster_root: PathBuf,
}

impl PostgresClusterInitializer {
    pub fn new(
        runtime_root: impl Into<PathBuf>,
        cluster_root: impl Into<PathBuf>,
    ) -> Result<Self, PostgresRuntimeError> {
        let runtime_root = runtime_root.into();
        let cluster_root = cluster_root.into();
        validate_clean_absolute_path(&runtime_root)?;
        validate_clean_absolute_path(&cluster_root)?;
        Ok(Self {
            runtime_root,
            cluster_root,
        })
    }

    #[must_use]
    pub fn inspect(&self) -> ClusterState {
        inspect_cluster(&self.cluster_root)
    }

    pub fn initialize(
        &self,
        credential: &BootstrapCredential,
    ) -> Result<ClusterInitOutcome, PostgresRuntimeError> {
        self.initialize_inner(credential, None)
    }

    /// Records an exit only after the same spawned initdb child was collected.
    /// Ready reuse, pre-spawn errors and unconfirmed exits leave no receipt.
    /// This does not add a deadline, cancellation or lifecycle callback.
    pub fn initialize_with_initdb_observation(
        &self,
        credential: &BootstrapCredential,
        observation: &mut Option<InitdbProcessExit>,
    ) -> Result<ClusterInitOutcome, PostgresRuntimeError> {
        *observation = None;
        self.initialize_inner(credential, Some(observation))
    }

    fn initialize_inner(
        &self,
        credential: &BootstrapCredential,
        observation: Option<&mut Option<InitdbProcessExit>>,
    ) -> Result<ClusterInitOutcome, PostgresRuntimeError> {
        validate_runtime(&self.runtime_root)?;
        match self.inspect() {
            ClusterState::Ready => return Ok(ClusterInitOutcome::AlreadyReady),
            ClusterState::Invalid => {
                return Err(PostgresRuntimeError::new(
                    PostgresRuntimeErrorKind::ExistingClusterInvalid,
                ));
            }
            ClusterState::Missing | ClusterState::Empty => {}
        }

        let cluster_parent = self.cluster_root.parent().ok_or_else(|| {
            PostgresRuntimeError::new(PostgresRuntimeErrorKind::ClusterPathInvalid)
        })?;
        fs::create_dir_all(cluster_parent).map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::ClusterPathInvalid, error)
        })?;
        let cluster_parent = cluster_parent.canonicalize().map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::ClusterPathInvalid, error)
        })?;
        let cluster_name = self.cluster_root.file_name().ok_or_else(|| {
            PostgresRuntimeError::new(PostgresRuntimeErrorKind::ClusterPathInvalid)
        })?;
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let staging_root = cluster_parent.join(format!(
            ".{}.initializing-{}-{sequence}",
            cluster_name.to_string_lossy(),
            std::process::id()
        ));
        let password_file = cluster_parent.join(format!(
            ".yichen-pg-password-{}-{sequence}",
            std::process::id()
        ));

        let mut staging = StagingCluster::create(staging_root)?;
        let password_guard = TemporaryPasswordFile::create(password_file, credential)?;
        run_initdb(
            &self.runtime_root,
            staging.path(),
            password_guard.path(),
            credential.username(),
            observation,
        )?;
        write_managed_configuration(staging.path())?;
        if inspect_cluster(staging.path()) != ClusterState::Ready {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::InitializedClusterInvalid,
            ));
        }

        if self.cluster_root.exists() {
            fs::remove_dir(&self.cluster_root).map_err(|error| {
                PostgresRuntimeError::io(PostgresRuntimeErrorKind::ClusterCommitFailed, error)
            })?;
        }
        fs::rename(staging.path(), &self.cluster_root).map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::ClusterCommitFailed, error)
        })?;
        staging.commit();
        Ok(ClusterInitOutcome::Created)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostgresRuntimeErrorKind {
    RuntimeUnavailable,
    RuntimeVersionMismatch,
    ClusterPathInvalid,
    ExistingClusterInvalid,
    InitializedClusterInvalid,
    ClusterInitializationFailed,
    ClusterInitializationDllInitFailed,
    ClusterConfigurationFailed,
    ClusterCommitFailed,
    InvalidCredential,
    RandomUnavailable,
    TemporarySecretFailed,
    PortUnavailable,
    ProcessIdMismatch,
    StartupFailed,
    StartupTimedOut,
    HealthCheckFailed,
    HealthCheckTimedOut,
    ShutdownFailed,
    DatabaseNameInvalid,
    DatabaseProcessNotRunning,
    DatabaseQueryFailed,
    DatabaseCreateFailed,
    MigrationSetInvalid,
    MigrationRegistryFailed,
    MigrationHistoryMismatch,
    MigrationDatabaseAhead,
    MigrationApplyFailed,
    BackupPathInvalid,
    BackupCreateFailed,
    BackupManifestInvalid,
    BackupIntegrityFailed,
    RestoreValidationFailed,
    ResourceSampleFailed,
}

#[derive(Debug)]
pub struct PostgresRuntimeError {
    kind: PostgresRuntimeErrorKind,
    io_kind: Option<std::io::ErrorKind>,
    process_exit_code: Option<i32>,
    process_exit_status_hex: Option<String>,
    process_stderr_tail: Option<String>,
}

impl PostgresRuntimeError {
    pub(crate) const fn new(kind: PostgresRuntimeErrorKind) -> Self {
        Self {
            kind,
            io_kind: None,
            process_exit_code: None,
            process_exit_status_hex: None,
            process_stderr_tail: None,
        }
    }

    pub(crate) fn io(kind: PostgresRuntimeErrorKind, error: std::io::Error) -> Self {
        Self {
            kind,
            io_kind: Some(error.kind()),
            process_exit_code: None,
            process_exit_status_hex: None,
            process_stderr_tail: None,
        }
    }

    pub(crate) fn process(kind: PostgresRuntimeErrorKind, exit_code: Option<i32>) -> Self {
        Self::process_with_stderr(kind, exit_code, None)
    }

    fn process_with_stderr(
        kind: PostgresRuntimeErrorKind,
        exit_code: Option<i32>,
        process_stderr_tail: Option<String>,
    ) -> Self {
        Self {
            kind,
            io_kind: None,
            process_exit_code: exit_code,
            process_exit_status_hex: exit_code.map(|code| format!("0x{:08X}", code as u32)),
            process_stderr_tail,
        }
    }

    #[must_use]
    pub const fn kind(&self) -> PostgresRuntimeErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn io_kind(&self) -> Option<std::io::ErrorKind> {
        self.io_kind
    }

    #[must_use]
    pub const fn process_exit_code(&self) -> Option<i32> {
        self.process_exit_code
    }

    #[must_use]
    pub fn process_exit_status_hex(&self) -> Option<&str> {
        self.process_exit_status_hex.as_deref()
    }

    #[must_use]
    pub fn process_stderr_tail(&self) -> Option<&str> {
        self.process_stderr_tail.as_deref()
    }
}

impl std::fmt::Display for PostgresRuntimeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self.kind {
            PostgresRuntimeErrorKind::RuntimeUnavailable => "PostgreSQL runtime is unavailable",
            PostgresRuntimeErrorKind::RuntimeVersionMismatch => {
                "PostgreSQL runtime version does not match"
            }
            PostgresRuntimeErrorKind::ClusterPathInvalid => "cluster path is invalid",
            PostgresRuntimeErrorKind::ExistingClusterInvalid => {
                "existing PostgreSQL cluster is incomplete or incompatible"
            }
            PostgresRuntimeErrorKind::InitializedClusterInvalid => {
                "initialized PostgreSQL cluster did not pass validation"
            }
            PostgresRuntimeErrorKind::ClusterInitializationFailed => {
                "PostgreSQL cluster initialization failed"
            }
            PostgresRuntimeErrorKind::ClusterInitializationDllInitFailed => {
                "PostgreSQL cluster initialization failed while loading a native dependency"
            }
            PostgresRuntimeErrorKind::ClusterConfigurationFailed => {
                "PostgreSQL cluster configuration failed"
            }
            PostgresRuntimeErrorKind::ClusterCommitFailed => "PostgreSQL cluster commit failed",
            PostgresRuntimeErrorKind::InvalidCredential => {
                "PostgreSQL bootstrap credential is invalid"
            }
            PostgresRuntimeErrorKind::RandomUnavailable => "secure random source is unavailable",
            PostgresRuntimeErrorKind::TemporarySecretFailed => {
                "temporary PostgreSQL credential file failed"
            }
            PostgresRuntimeErrorKind::PortUnavailable => "loopback port is unavailable",
            PostgresRuntimeErrorKind::ProcessIdMismatch => "managed process ID does not match",
            PostgresRuntimeErrorKind::StartupFailed => "PostgreSQL process startup failed",
            PostgresRuntimeErrorKind::StartupTimedOut => "PostgreSQL startup timed out",
            PostgresRuntimeErrorKind::HealthCheckFailed => "PostgreSQL health check failed",
            PostgresRuntimeErrorKind::HealthCheckTimedOut => "PostgreSQL health check timed out",
            PostgresRuntimeErrorKind::ShutdownFailed => "PostgreSQL normal shutdown failed",
            PostgresRuntimeErrorKind::DatabaseNameInvalid => {
                "PostgreSQL workspace database key is invalid"
            }
            PostgresRuntimeErrorKind::DatabaseProcessNotRunning => {
                "PostgreSQL process is not running"
            }
            PostgresRuntimeErrorKind::DatabaseQueryFailed => {
                "PostgreSQL database catalog query failed"
            }
            PostgresRuntimeErrorKind::DatabaseCreateFailed => "PostgreSQL database creation failed",
            PostgresRuntimeErrorKind::MigrationSetInvalid => "PostgreSQL migration set is invalid",
            PostgresRuntimeErrorKind::MigrationRegistryFailed => {
                "PostgreSQL migration registry failed"
            }
            PostgresRuntimeErrorKind::MigrationHistoryMismatch => {
                "PostgreSQL migration history does not match registered content"
            }
            PostgresRuntimeErrorKind::MigrationDatabaseAhead => {
                "PostgreSQL database migration version is newer than the application"
            }
            PostgresRuntimeErrorKind::MigrationApplyFailed => {
                "PostgreSQL migration transaction failed"
            }
            PostgresRuntimeErrorKind::BackupPathInvalid => "PostgreSQL backup path is invalid",
            PostgresRuntimeErrorKind::BackupCreateFailed => "PostgreSQL backup creation failed",
            PostgresRuntimeErrorKind::BackupManifestInvalid => {
                "PostgreSQL backup manifest is invalid"
            }
            PostgresRuntimeErrorKind::BackupIntegrityFailed => {
                "PostgreSQL backup integrity validation failed"
            }
            PostgresRuntimeErrorKind::RestoreValidationFailed => {
                "PostgreSQL temporary restore validation failed"
            }
            PostgresRuntimeErrorKind::ResourceSampleFailed => {
                "PostgreSQL process resource sample failed"
            }
        })
    }
}

impl std::error::Error for PostgresRuntimeError {}

struct StagingCluster {
    path: PathBuf,
    committed: bool,
}

impl StagingCluster {
    fn create(path: PathBuf) -> Result<Self, PostgresRuntimeError> {
        if path.exists() {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::ClusterPathInvalid,
            ));
        }
        fs::create_dir(&path).map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::ClusterPathInvalid, error)
        })?;
        let staging = Self {
            path,
            committed: false,
        };
        yichen_postgres_win_spawn::prepare_cluster_directory(staging.path()).map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::ClusterPathInvalid, error)
        })?;
        Ok(staging)
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for StagingCluster {
    fn drop(&mut self) {
        if !self.committed && self.path.is_dir() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

struct TemporaryPasswordFile(PathBuf);

impl TemporaryPasswordFile {
    fn create(
        path: PathBuf,
        credential: &BootstrapCredential,
    ) -> Result<Self, PostgresRuntimeError> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = options.open(&path).map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::TemporarySecretFailed, error)
        })?;
        let guard = Self(path);
        yichen_postgres_win_spawn::prepare_password_file(&guard.0).map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::TemporarySecretFailed, error)
        })?;
        file.write_all(credential.expose_secret().as_bytes())
            .and_then(|()| file.write_all(b"\n"))
            .and_then(|()| file.sync_all())
            .map_err(|error| {
                PostgresRuntimeError::io(PostgresRuntimeErrorKind::TemporarySecretFailed, error)
            })?;
        Ok(guard)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TemporaryPasswordFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn validate_runtime(runtime_root: &Path) -> Result<(), PostgresRuntimeError> {
    for relative in [
        "bin/postgres.exe",
        "bin/initdb.exe",
        "bin/pg_ctl.exe",
        "share/postgres.bki",
    ] {
        if !runtime_root.join(relative).is_file() {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::RuntimeUnavailable,
            ));
        }
    }
    let mut command = hidden_command(path_for_process(&runtime_root.join("bin/postgres.exe")));
    command.arg("--version");
    let output = command.output().map_err(|error| {
        PostgresRuntimeError::io(PostgresRuntimeErrorKind::RuntimeUnavailable, error)
    })?;
    if !output.status.success()
        || String::from_utf8_lossy(&output.stdout).trim() != EXPECTED_POSTGRES_VERSION
    {
        return Err(PostgresRuntimeError::process(
            PostgresRuntimeErrorKind::RuntimeVersionMismatch,
            output.status.code(),
        ));
    }
    Ok(())
}

fn run_initdb(
    runtime_root: &Path,
    staging_root: &Path,
    password_file: &Path,
    username: &str,
    observation: Option<&mut Option<InitdbProcessExit>>,
) -> Result<(), PostgresRuntimeError> {
    let mut command = initdb_command(runtime_root, staging_root, password_file, username);
    let output = match observation {
        Some(observation) => observed_initdb_output(&mut command, observation),
        None => command.output(),
    }
    .map_err(|error| {
        PostgresRuntimeError::io(PostgresRuntimeErrorKind::ClusterInitializationFailed, error)
    })?;
    require_initdb_success(output, runtime_root, staging_root, password_file)
}

fn observed_initdb_output(
    command: &mut Command,
    observation: &mut Option<InitdbProcessExit>,
) -> std::io::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn()?;
    let process_id = child.id();
    let output = child.wait_with_output()?;
    *observation = Some(InitdbProcessExit {
        process_id,
        exit_code: output.status.code(),
        successful: output.status.success(),
    });
    Ok(output)
}

fn initdb_command(
    runtime_root: &Path,
    staging_root: &Path,
    password_file: &Path,
    username: &str,
) -> std::process::Command {
    let process_staging_root = path_for_process(staging_root);
    let process_password_file = path_for_process(password_file);
    let mut command = hidden_command(path_for_process(&runtime_root.join("bin/initdb.exe")));
    command
        .arg("-D")
        .arg(&process_staging_root)
        .arg(format!("--username={username}"))
        .arg(format!("--pwfile={}", process_password_file.display()))
        .arg("--encoding=UTF8")
        .arg("--locale=C")
        .arg("--auth-host=scram-sha-256")
        .arg("--auth-local=scram-sha-256")
        .env_remove("PGDATA")
        // This is PostgreSQL's private recursion sentinel. It must never be
        // inherited from the desktop host or initdb could skip its first
        // upstream-managed restricted-token re-exec.
        .env_remove("PG_RESTRICT_EXEC")
        .current_dir(path_for_process(&runtime_root.join("bin")));
    // PostgreSQL's Windows initdb frontend owns its upstream-maintained
    // restricted-token re-exec and private recursion guard. An outer token
    // wrapper would replace that supported first-launch path.
    command
}

fn write_managed_configuration(cluster_root: &Path) -> Result<(), PostgresRuntimeError> {
    let config_path = cluster_root.join("postgresql.conf");
    let mut config = OpenOptions::new()
        .append(true)
        .open(&config_path)
        .map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::ClusterConfigurationFailed, error)
        })?;
    config
        .write_all(
            format!(
                "\n{MANAGED_CONFIG_MARKER}\nlisten_addresses = '127.0.0.1'\npassword_encryption = 'scram-sha-256'\nssl = off\n"
            )
            .as_bytes(),
        )
        .and_then(|()| config.sync_all())
        .map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::ClusterConfigurationFailed, error)
        })?;

    let hba = format!(
        "{MANAGED_HBA_MARKER}\nhost all all 127.0.0.1/32 scram-sha-256\nhost all all 0.0.0.0/0 reject\nhost all all ::0/0 reject\n"
    );
    write_synced(cluster_root.join("pg_hba.conf"), hba.as_bytes())
}

fn write_synced(path: PathBuf, content: &[u8]) -> Result<(), PostgresRuntimeError> {
    let mut file = File::create(path).map_err(|error| {
        PostgresRuntimeError::io(PostgresRuntimeErrorKind::ClusterConfigurationFailed, error)
    })?;
    file.write_all(content)
        .and_then(|()| file.sync_all())
        .map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::ClusterConfigurationFailed, error)
        })
}

fn inspect_cluster(path: &Path) -> ClusterState {
    if !path.exists() {
        return ClusterState::Missing;
    }
    if !path.is_dir() {
        return ClusterState::Invalid;
    }
    let Ok(mut entries) = path.read_dir() else {
        return ClusterState::Invalid;
    };
    if entries.next().is_none() {
        return ClusterState::Empty;
    }

    let version = fs::read_to_string(path.join("PG_VERSION"));
    let config = fs::read_to_string(path.join("postgresql.conf"));
    let hba = fs::read_to_string(path.join("pg_hba.conf"));
    let valid = version.is_ok_and(|value| value.trim() == EXPECTED_CLUSTER_MAJOR)
        && config.is_ok_and(|value| {
            value.contains(MANAGED_CONFIG_MARKER)
                && value.contains("listen_addresses = '127.0.0.1'")
        })
        && hba.is_ok_and(|value| {
            value.contains(MANAGED_HBA_MARKER)
                && value.contains("127.0.0.1/32 scram-sha-256")
                && !value.lines().any(|line| {
                    let active = line.trim();
                    !active.starts_with('#')
                        && active
                            .split_ascii_whitespace()
                            .any(|field| field.eq_ignore_ascii_case("trust"))
                })
        })
        && path.join("base").is_dir()
        && path.join("global").is_dir()
        && path.join("pg_wal").is_dir();
    if valid {
        ClusterState::Ready
    } else {
        ClusterState::Invalid
    }
}

fn validate_clean_absolute_path(path: &Path) -> Result<(), PostgresRuntimeError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|component| component == Component::ParentDir)
    {
        return Err(PostgresRuntimeError::new(
            PostgresRuntimeErrorKind::ClusterPathInvalid,
        ));
    }
    Ok(())
}

fn require_initdb_success(
    output: Output,
    runtime_root: &Path,
    staging_root: &Path,
    password_file: &Path,
) -> Result<(), PostgresRuntimeError> {
    if output.status.success() {
        Ok(())
    } else {
        let exit_code = output.status.code();
        let kind = initdb_failure_kind(exit_code);
        let stderr_tail = redacted_process_stderr_tail(
            &output.stderr,
            &[
                (password_file, "<password-file>"),
                (staging_root, "<cluster-staging>"),
                (runtime_root, "<postgres-runtime>"),
            ],
        );
        Err(PostgresRuntimeError::process_with_stderr(
            kind,
            exit_code,
            stderr_tail,
        ))
    }
}

fn initdb_failure_kind(exit_code: Option<i32>) -> PostgresRuntimeErrorKind {
    if exit_code.map(|code| code as u32) == Some(STATUS_DLL_INIT_FAILED) {
        PostgresRuntimeErrorKind::ClusterInitializationDllInitFailed
    } else {
        PostgresRuntimeErrorKind::ClusterInitializationFailed
    }
}

fn redacted_process_stderr_tail(stderr: &[u8], private_paths: &[(&Path, &str)]) -> Option<String> {
    let mut redacted = String::from_utf8_lossy(stderr).into_owned();
    for (path, replacement) in private_paths {
        let process_path = path_for_process(path);
        let mut spellings = vec![
            path.to_string_lossy().into_owned(),
            process_path.to_string_lossy().into_owned(),
        ];
        spellings.extend(
            spellings
                .clone()
                .into_iter()
                .map(|value| value.replace('\\', "/")),
        );
        spellings.sort_by_key(|value| std::cmp::Reverse(value.len()));
        spellings.dedup();
        for spelling in spellings {
            if !spelling.is_empty() {
                redacted = redacted.replace(&spelling, replacement);
            }
        }
    }
    if redacted.trim().is_empty() {
        return None;
    }

    let character_count = redacted.chars().count();
    if character_count <= PROCESS_STDERR_TAIL_CHARS {
        return Some(redacted);
    }
    let tail_start = redacted
        .char_indices()
        .nth(character_count - PROCESS_STDERR_TAIL_CHARS)
        .map_or(0, |(index, _)| index);
    Some(format!("[truncated]\n{}", &redacted[tail_start..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation_child_command(mode: &str) -> Command {
        let mut command = hidden_command(std::env::current_exe().expect("current test harness"));
        command
            .args([
                "cluster::tests::initdb_observation_child_fixture",
                "--ignored",
                "--exact",
                "--nocapture",
            ])
            .env("YICHEN_INITDB_OBSERVATION_CHILD", mode);
        command
    }

    #[test]
    #[ignore = "subprocess fixture for the initdb observation unit tests; no PostgreSQL"]
    fn initdb_observation_child_fixture() {
        let mode = std::env::var("YICHEN_INITDB_OBSERVATION_CHILD").expect("owned child mode");
        println!("observed-initdb-fixture-pid={}", std::process::id());
        eprintln!("observed-initdb-fixture-stderr");
        assert_eq!(mode, "success", "controlled observation fixture failure");
    }

    #[test]
    fn initdb_observation_records_the_same_child_exit_and_captured_streams() {
        let mut observation = None;
        let output = observed_initdb_output(
            &mut observation_child_command("success"),
            &mut observation,
        )
        .expect("collect owned test child");
        let exit = observation.expect("collected child exit");
        assert!(exit.process_id() > 0 && exit.process_id() != std::process::id());
        assert!(String::from_utf8_lossy(&output.stdout).contains(&format!(
            "observed-initdb-fixture-pid={}",
            exit.process_id()
        )));
        assert!(String::from_utf8_lossy(&output.stderr).contains("observed-initdb-fixture-stderr"));
        assert!(exit.successful());
        assert_eq!(exit.exit_code(), Some(0));
    }

    #[test]
    fn initdb_observation_keeps_nonzero_exit_and_original_error_mapping() {
        let mut observation = None;
        let output = observed_initdb_output(
            &mut observation_child_command("failure"),
            &mut observation,
        )
        .expect("collect failed owned test child");
        let exit = observation.expect("failed child still exited");
        assert!(!exit.successful());
        assert_eq!(exit.exit_code(), Some(101));
        let root = std::env::temp_dir().join("yichen-initdb-observation-error");
        let error = require_initdb_success(
            output,
            &root.join("runtime"),
            &root.join("staging"),
            &root.join("password"),
        )
        .expect_err("original initdb failure");
        assert_eq!(error.kind(), PostgresRuntimeErrorKind::ClusterInitializationFailed);
        assert_eq!(error.process_exit_code(), exit.exit_code());
        assert!(error.process_stderr_tail().unwrap().contains("observed-initdb-fixture-stderr"));
    }

    #[test]
    fn initdb_observation_clears_stale_receipts_and_does_not_claim_spawn_errors() {
        let root = std::env::temp_dir().join(format!(
            "yichen-initdb-observation-missing-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let initializer = PostgresClusterInitializer::new(&root, root.join("cluster")).unwrap();
        let mut observation = Some(InitdbProcessExit {
            process_id: 1,
            exit_code: Some(0),
            successful: true,
        });
        let error = initializer
            .initialize_with_initdb_observation(
                &BootstrapCredential::from_secret("9".repeat(64)).unwrap(),
                &mut observation,
            )
            .expect_err("no runtime and no child");
        assert_eq!(error.kind(), PostgresRuntimeErrorKind::RuntimeUnavailable);
        assert!(observation.is_none());
        assert!(observed_initdb_output(&mut hidden_command(root.join("absent.exe")), &mut observation).is_err());
        assert!(observation.is_none());
    }

    #[test]
    fn generated_credential_is_long_and_debug_redacted() {
        let credential = BootstrapCredential::generate().expect("generate credential");
        assert_eq!(credential.username(), INTERNAL_USERNAME);
        assert_eq!(credential.expose_secret().len(), 64);
        let debug = format!("{credential:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains(credential.expose_secret()));
    }

    #[test]
    fn credential_rejects_short_or_quoted_values() {
        assert!(BootstrapCredential::from_secret("short").is_err());
        assert!(BootstrapCredential::from_secret("a".repeat(31) + "'").is_err());
    }

    #[test]
    fn initdb_command_removes_external_restriction_guard() {
        let root = std::env::temp_dir().join("yichen-initdb-command-test");
        let command = initdb_command(
            &root.join("runtime"),
            &root.join("cluster"),
            &root.join("password.txt"),
            INTERNAL_USERNAME,
        );

        let restriction_guard = command.get_envs().find_map(|(name, value)| {
            (name == std::ffi::OsStr::new("PG_RESTRICT_EXEC")).then_some(value)
        });
        assert!(matches!(restriction_guard, Some(None)));
    }

    #[test]
    fn initdb_loader_failure_keeps_signed_and_hex_status() {
        let signed_status = STATUS_DLL_INIT_FAILED as i32;
        let error = PostgresRuntimeError::process_with_stderr(
            initdb_failure_kind(Some(signed_status)),
            Some(signed_status),
            Some("native loader failed".to_owned()),
        );

        assert_eq!(
            error.kind(),
            PostgresRuntimeErrorKind::ClusterInitializationDllInitFailed
        );
        assert_eq!(error.process_exit_code(), Some(-1_073_741_502));
        assert_eq!(error.process_exit_status_hex(), Some("0xC0000142"));
        assert_eq!(error.process_stderr_tail(), Some("native loader failed"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_exit_status_exposes_dll_init_ntstatus() {
        use std::os::windows::process::ExitStatusExt;

        let status = std::process::ExitStatus::from_raw(STATUS_DLL_INIT_FAILED);
        assert_eq!(status.code(), Some(STATUS_DLL_INIT_FAILED as i32));
        assert_eq!(
            initdb_failure_kind(status.code()),
            PostgresRuntimeErrorKind::ClusterInitializationDllInitFailed
        );
    }

    #[test]
    fn initdb_normal_nonzero_and_spawn_failures_remain_distinct() {
        assert_eq!(
            initdb_failure_kind(Some(1)),
            PostgresRuntimeErrorKind::ClusterInitializationFailed
        );
        let spawn_error = PostgresRuntimeError::io(
            PostgresRuntimeErrorKind::ClusterInitializationFailed,
            std::io::Error::new(std::io::ErrorKind::NotFound, "missing initdb"),
        );
        assert_eq!(spawn_error.io_kind(), Some(std::io::ErrorKind::NotFound));
        assert_eq!(spawn_error.process_exit_code(), None);
        assert_eq!(spawn_error.process_exit_status_hex(), None);
        assert_eq!(spawn_error.process_stderr_tail(), None);
    }

    #[test]
    fn initdb_stderr_tail_is_bounded_and_redacts_private_paths() {
        let runtime = Path::new(r"C:\Users\private\Yichen\runtime\postgresql");
        let staging = Path::new(r"C:\Users\private\Yichen\data\.cluster.initializing");
        let password = Path::new(r"C:\Users\private\Yichen\data\.password-secret");
        let stderr = format!(
            "{}failed to read {} while writing {} from {}",
            "x".repeat(PROCESS_STDERR_TAIL_CHARS + 128),
            password.display(),
            staging.display(),
            runtime.display(),
        );

        let tail = redacted_process_stderr_tail(
            stderr.as_bytes(),
            &[
                (password, "<password-file>"),
                (staging, "<cluster-staging>"),
                (runtime, "<postgres-runtime>"),
            ],
        )
        .expect("stderr tail");

        assert!(tail.starts_with("[truncated]\n"));
        assert!(tail.contains("<password-file>"));
        assert!(tail.contains("<cluster-staging>"));
        assert!(tail.contains("<postgres-runtime>"));
        assert!(!tail.contains("C:\\Users\\private"));
        assert!(tail.chars().count() <= PROCESS_STDERR_TAIL_CHARS + "[truncated]\n".len());
    }

    #[test]
    fn missing_and_non_directory_clusters_are_distinct() {
        let root = std::env::temp_dir().join(format!(
            "yichen-cluster-state-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        assert_eq!(inspect_cluster(&root), ClusterState::Missing);
        fs::write(&root, b"not a cluster").expect("create invalid path");
        assert_eq!(inspect_cluster(&root), ClusterState::Invalid);
        fs::remove_file(root).expect("remove fixture");
    }
}
