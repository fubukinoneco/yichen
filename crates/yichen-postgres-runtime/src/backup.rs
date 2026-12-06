use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cluster::{PostgresRuntimeError, PostgresRuntimeErrorKind};
use crate::database::{DatabaseTarget, DatabaseTargetKind, PostgresDatabaseCatalog};
use crate::migration::{MigrationApplyReport, MigrationSet};
use crate::process_command::{
    command_output_with_timeout, command_status_with_timeout, hidden_command, path_for_process,
};

const BACKUP_SCHEMA_VERSION: u32 = 1;
const POSTGRES_VERSION: &str = "17.10";
const DUMP_FILE_NAME: &str = "database.dump";
const MANIFEST_FILE_NAME: &str = "manifest.json";
const BACKUP_COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
const BACKUP_ADMIN_TIMEOUT: Duration = Duration::from_secs(20);
const BACKUP_QUERY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupKind {
    Manual,
    MigrationPreflight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupDatabaseKind {
    System,
    Workspace,
}

impl From<DatabaseTargetKind> for BackupDatabaseKind {
    fn from(value: DatabaseTargetKind) -> Self {
        match value {
            DatabaseTargetKind::System => Self::System,
            DatabaseTargetKind::Workspace => Self::Workspace,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifest {
    pub schema_version: u32,
    pub backup_id: String,
    pub kind: BackupKind,
    pub database_kind: BackupDatabaseKind,
    pub database_name: String,
    pub postgres_version: String,
    pub application_version: String,
    pub created_at_unix_ms: u64,
    pub dump_file: String,
    pub dump_size_bytes: u64,
    pub dump_sha256: String,
    pub migration_history_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatabaseBackup {
    directory: PathBuf,
    manifest: BackupManifest,
}

impl DatabaseBackup {
    pub fn load(backup_root: &Path, backup_id: &str) -> Result<Self, PostgresRuntimeError> {
        if !is_lower_hex(backup_id, 32) {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::BackupPathInvalid,
            ));
        }
        let backup_root = backup_root.canonicalize().map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::BackupPathInvalid, error)
        })?;
        let directory = backup_root
            .join(backup_id)
            .canonicalize()
            .map_err(|error| {
                PostgresRuntimeError::io(PostgresRuntimeErrorKind::BackupPathInvalid, error)
            })?;
        if !directory.starts_with(&backup_root) || !directory.is_dir() {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::BackupPathInvalid,
            ));
        }
        let manifest = read_manifest(&directory)?;
        if manifest.backup_id != backup_id {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::BackupManifestInvalid,
            ));
        }
        let backup = Self {
            directory,
            manifest,
        };
        backup.validate_integrity()?;
        Ok(backup)
    }

    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    #[must_use]
    pub const fn manifest(&self) -> &BackupManifest {
        &self.manifest
    }

    pub fn validate_integrity(&self) -> Result<(), PostgresRuntimeError> {
        validate_manifest(&self.manifest)?;
        let dump_path = self.directory.join(&self.manifest.dump_file);
        let metadata = dump_path.metadata().map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::BackupIntegrityFailed, error)
        })?;
        if metadata.len() != self.manifest.dump_size_bytes
            || sha256_file(&dump_path)? != self.manifest.dump_sha256
        {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::BackupIntegrityFailed,
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreValidationReport {
    pub backup_id: String,
    pub database_name: String,
    pub migration_history_sha256: String,
    pub temporary_database_removed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationWithBackupReport {
    pub backup: DatabaseBackup,
    pub migration: MigrationApplyReport,
}

pub struct PostgresBackupService<'a> {
    catalog: &'a PostgresDatabaseCatalog<'a>,
    backup_root: PathBuf,
    application_version: String,
}

impl<'a> PostgresBackupService<'a> {
    pub fn new(
        catalog: &'a PostgresDatabaseCatalog<'a>,
        backup_root: &Path,
        application_version: impl Into<String>,
    ) -> Result<Self, PostgresRuntimeError> {
        validate_clean_absolute_path(backup_root)?;
        fs::create_dir_all(backup_root).map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::BackupPathInvalid, error)
        })?;
        let backup_root = backup_root.canonicalize().map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::BackupPathInvalid, error)
        })?;
        let application_version = application_version.into();
        if application_version.is_empty()
            || application_version.len() > 32
            || !application_version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
        {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::BackupManifestInvalid,
            ));
        }
        Ok(Self {
            catalog,
            backup_root,
            application_version,
        })
    }

    pub fn create_backup(
        &self,
        target: &DatabaseTarget,
        kind: BackupKind,
    ) -> Result<DatabaseBackup, PostgresRuntimeError> {
        if !self.catalog.database_exists(target)? {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::DatabaseQueryFailed,
            ));
        }
        let backup_id = random_hex_id()?;
        let staging_path = self.backup_root.join(format!(".{backup_id}.staging"));
        let final_path = self.backup_root.join(&backup_id);
        if staging_path.exists() || final_path.exists() {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::BackupCreateFailed,
            ));
        }
        let mut staging = BackupStaging::create(staging_path)?;
        let before_history = self.migration_history(target)?;
        let dump_path = staging.path().join(DUMP_FILE_NAME);
        self.run_pg_dump(target, &dump_path)?;
        let after_history = self.migration_history(target)?;
        if before_history != after_history {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::BackupCreateFailed,
            ));
        }
        let dump_size_bytes = dump_path
            .metadata()
            .map_err(|error| {
                PostgresRuntimeError::io(PostgresRuntimeErrorKind::BackupCreateFailed, error)
            })?
            .len();
        let manifest = BackupManifest {
            schema_version: BACKUP_SCHEMA_VERSION,
            backup_id: backup_id.clone(),
            kind,
            database_kind: target.kind().into(),
            database_name: target.database_name().to_owned(),
            postgres_version: POSTGRES_VERSION.to_owned(),
            application_version: self.application_version.clone(),
            created_at_unix_ms: unix_time_ms()?,
            dump_file: DUMP_FILE_NAME.to_owned(),
            dump_size_bytes,
            dump_sha256: sha256_file(&dump_path)?,
            migration_history_sha256: sha256_bytes(before_history.as_bytes()),
        };
        write_manifest(staging.path(), &manifest)?;
        fs::rename(staging.path(), &final_path).map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::BackupCreateFailed, error)
        })?;
        staging.commit();
        let backup = DatabaseBackup {
            directory: final_path,
            manifest,
        };
        backup.validate_integrity()?;
        Ok(backup)
    }

    pub fn apply_migrations_with_backup(
        &self,
        target: &DatabaseTarget,
        set: &MigrationSet,
    ) -> Result<MigrationWithBackupReport, PostgresRuntimeError> {
        let backup = self.create_backup(target, BackupKind::MigrationPreflight)?;
        let migration = self.catalog.apply_migrations(target, set)?;
        Ok(MigrationWithBackupReport { backup, migration })
    }

    pub fn validate_restore(
        &self,
        backup: &DatabaseBackup,
    ) -> Result<RestoreValidationReport, PostgresRuntimeError> {
        backup.validate_integrity()?;
        if backup.manifest.postgres_version != POSTGRES_VERSION {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::BackupManifestInvalid,
            ));
        }
        let temporary_name = format!("yichen_restore_{}", random_hex_id()?);
        self.create_temporary_database(&temporary_name)?;
        let mut temporary = TemporaryDatabase::new(self, temporary_name.clone());
        self.run_pg_restore(&temporary_name, &backup.directory.join(DUMP_FILE_NAME))?;
        if self.scalar_query(&temporary_name, "SELECT 1")? != "1" {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::RestoreValidationFailed,
            ));
        }
        let restored_history = self.migration_history_by_name(&temporary_name)?;
        let history_hash = sha256_bytes(restored_history.as_bytes());
        if history_hash != backup.manifest.migration_history_sha256 {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::RestoreValidationFailed,
            ));
        }
        temporary.drop_now()?;
        Ok(RestoreValidationReport {
            backup_id: backup.manifest.backup_id.clone(),
            database_name: backup.manifest.database_name.clone(),
            migration_history_sha256: history_hash,
            temporary_database_removed: true,
        })
    }

    fn run_pg_dump(
        &self,
        target: &DatabaseTarget,
        dump_path: &Path,
    ) -> Result<(), PostgresRuntimeError> {
        let mut command = self.command("pg_dump.exe");
        command
            .arg("--format=custom")
            .arg("--no-owner")
            .arg("--no-privileges")
            .arg(format!("--file={}", path_for_process(dump_path).display()))
            .arg(format!("--dbname={}", target.database_name()))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let status =
            command_status_with_timeout(command, BACKUP_COMMAND_TIMEOUT).map_err(|error| {
                PostgresRuntimeError::io(
                    PostgresRuntimeErrorKind::BackupCreateFailed,
                    error.into_io_error(),
                )
            })?;
        if status.success() {
            Ok(())
        } else {
            Err(PostgresRuntimeError::process(
                PostgresRuntimeErrorKind::BackupCreateFailed,
                status.code(),
            ))
        }
    }

    fn run_pg_restore(
        &self,
        database_name: &str,
        dump_path: &Path,
    ) -> Result<(), PostgresRuntimeError> {
        let mut command = self.command("pg_restore.exe");
        command
            .arg("--exit-on-error")
            .arg("--single-transaction")
            .arg("--no-owner")
            .arg("--no-privileges")
            .arg(format!("--dbname={database_name}"))
            .arg(path_for_process(dump_path))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let status =
            command_status_with_timeout(command, BACKUP_COMMAND_TIMEOUT).map_err(|error| {
                PostgresRuntimeError::io(
                    PostgresRuntimeErrorKind::RestoreValidationFailed,
                    error.into_io_error(),
                )
            })?;
        if status.success() {
            Ok(())
        } else {
            Err(PostgresRuntimeError::process(
                PostgresRuntimeErrorKind::RestoreValidationFailed,
                status.code(),
            ))
        }
    }

    fn create_temporary_database(&self, database_name: &str) -> Result<(), PostgresRuntimeError> {
        let mut command = self.command("createdb.exe");
        command
            .arg("--maintenance-db=postgres")
            .arg("--template=template0")
            .arg("--encoding=UTF8")
            .arg(database_name)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let status =
            command_status_with_timeout(command, BACKUP_ADMIN_TIMEOUT).map_err(|error| {
                PostgresRuntimeError::io(
                    PostgresRuntimeErrorKind::RestoreValidationFailed,
                    error.into_io_error(),
                )
            })?;
        if status.success() {
            Ok(())
        } else {
            Err(PostgresRuntimeError::process(
                PostgresRuntimeErrorKind::RestoreValidationFailed,
                status.code(),
            ))
        }
    }

    fn drop_temporary_database(&self, database_name: &str) -> Result<(), PostgresRuntimeError> {
        let mut command = self.command("dropdb.exe");
        command
            .arg("--if-exists")
            .arg("--maintenance-db=postgres")
            .arg(database_name)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let status =
            command_status_with_timeout(command, BACKUP_ADMIN_TIMEOUT).map_err(|error| {
                PostgresRuntimeError::io(
                    PostgresRuntimeErrorKind::RestoreValidationFailed,
                    error.into_io_error(),
                )
            })?;
        if status.success() {
            Ok(())
        } else {
            Err(PostgresRuntimeError::process(
                PostgresRuntimeErrorKind::RestoreValidationFailed,
                status.code(),
            ))
        }
    }

    fn migration_history(&self, target: &DatabaseTarget) -> Result<String, PostgresRuntimeError> {
        self.migration_history_by_name(target.database_name())
    }

    fn migration_history_by_name(
        &self,
        database_name: &str,
    ) -> Result<String, PostgresRuntimeError> {
        let exists = self.scalar_query(
            database_name,
            "SELECT to_regclass('yichen_runtime.schema_migrations') IS NOT NULL",
        )?;
        if exists == "f" {
            return Ok(String::new());
        }
        if exists != "t" {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::BackupCreateFailed,
            ));
        }
        let history = self.scalar_query(
            database_name,
            "SELECT string_agg(module_name || E'\\t' || version || E'\\t' || checksum, E'\\n' ORDER BY module_name, version) FROM yichen_runtime.schema_migrations",
        )?;
        Ok(history)
    }

    fn scalar_query(
        &self,
        database_name: &str,
        query: &str,
    ) -> Result<String, PostgresRuntimeError> {
        let mut command = self.command("psql.exe");
        command
            .arg(format!("--dbname={database_name}"))
            .arg("--tuples-only")
            .arg("--no-align")
            .arg(format!("--command={query}"));
        let output =
            command_output_with_timeout(command, BACKUP_QUERY_TIMEOUT).map_err(|error| {
                PostgresRuntimeError::io(
                    PostgresRuntimeErrorKind::RestoreValidationFailed,
                    error.into_io_error(),
                )
            })?;
        if !output.status.success() {
            return Err(PostgresRuntimeError::process(
                PostgresRuntimeErrorKind::RestoreValidationFailed,
                output.status.code(),
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    fn command(&self, executable: &str) -> std::process::Command {
        let mut command = hidden_command(path_for_process(
            &self.catalog.runtime_root.join("bin").join(executable),
        ));
        command
            .arg("--no-password")
            .arg("--host=127.0.0.1")
            .arg(format!("--port={}", self.catalog.port))
            .arg(format!("--username={}", self.catalog.credential.username()))
            .env("PGPASSWORD", self.catalog.credential.expose_secret())
            .env_remove("PGPASSFILE")
            .stdin(Stdio::null());
        command
    }
}

struct BackupStaging {
    path: PathBuf,
    committed: bool,
}

impl BackupStaging {
    fn create(path: PathBuf) -> Result<Self, PostgresRuntimeError> {
        fs::create_dir(&path).map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::BackupCreateFailed, error)
        })?;
        Ok(Self {
            path,
            committed: false,
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for BackupStaging {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

struct TemporaryDatabase<'service, 'catalog> {
    service: &'service PostgresBackupService<'catalog>,
    database_name: String,
    active: bool,
}

impl<'service, 'catalog> TemporaryDatabase<'service, 'catalog> {
    fn new(service: &'service PostgresBackupService<'catalog>, database_name: String) -> Self {
        Self {
            service,
            database_name,
            active: true,
        }
    }

    fn drop_now(&mut self) -> Result<(), PostgresRuntimeError> {
        self.service.drop_temporary_database(&self.database_name)?;
        self.active = false;
        Ok(())
    }
}

impl Drop for TemporaryDatabase<'_, '_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.service.drop_temporary_database(&self.database_name);
        }
    }
}

fn write_manifest(directory: &Path, manifest: &BackupManifest) -> Result<(), PostgresRuntimeError> {
    let mut file = File::create(directory.join(MANIFEST_FILE_NAME)).map_err(|error| {
        PostgresRuntimeError::io(PostgresRuntimeErrorKind::BackupCreateFailed, error)
    })?;
    serde_json::to_writer_pretty(&mut file, manifest)
        .map_err(|_| PostgresRuntimeError::new(PostgresRuntimeErrorKind::BackupManifestInvalid))?;
    file.write_all(b"\n")
        .and_then(|()| file.sync_all())
        .map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::BackupCreateFailed, error)
        })
}

fn read_manifest(directory: &Path) -> Result<BackupManifest, PostgresRuntimeError> {
    let file = File::open(directory.join(MANIFEST_FILE_NAME)).map_err(|error| {
        PostgresRuntimeError::io(PostgresRuntimeErrorKind::BackupManifestInvalid, error)
    })?;
    serde_json::from_reader(file)
        .map_err(|_| PostgresRuntimeError::new(PostgresRuntimeErrorKind::BackupManifestInvalid))
}

fn validate_manifest(manifest: &BackupManifest) -> Result<(), PostgresRuntimeError> {
    let valid = manifest.schema_version == BACKUP_SCHEMA_VERSION
        && is_lower_hex(&manifest.backup_id, 32)
        && manifest.postgres_version == POSTGRES_VERSION
        && manifest.dump_file == DUMP_FILE_NAME
        && is_lower_hex(&manifest.dump_sha256, 64)
        && is_lower_hex(&manifest.migration_history_sha256, 64)
        && !manifest.database_name.is_empty();
    if valid {
        Ok(())
    } else {
        Err(PostgresRuntimeError::new(
            PostgresRuntimeErrorKind::BackupManifestInvalid,
        ))
    }
}

fn random_hex_id() -> Result<String, PostgresRuntimeError> {
    let mut random = [0_u8; 16];
    getrandom::fill(&mut random)
        .map_err(|_| PostgresRuntimeError::new(PostgresRuntimeErrorKind::RandomUnavailable))?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn sha256_file(path: &Path) -> Result<String, PostgresRuntimeError> {
    let mut file = File::open(path).map_err(|error| {
        PostgresRuntimeError::io(PostgresRuntimeErrorKind::BackupIntegrityFailed, error)
    })?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| {
            PostgresRuntimeError::io(PostgresRuntimeErrorKind::BackupIntegrityFailed, error)
        })?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn sha256_bytes(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

fn unix_time_ms() -> Result<u64, PostgresRuntimeError> {
    let milliseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| PostgresRuntimeError::new(PostgresRuntimeErrorKind::BackupManifestInvalid))?
        .as_millis();
    u64::try_from(milliseconds)
        .map_err(|_| PostgresRuntimeError::new(PostgresRuntimeErrorKind::BackupManifestInvalid))
}

fn validate_clean_absolute_path(path: &Path) -> Result<(), PostgresRuntimeError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|component| component == Component::ParentDir)
    {
        return Err(PostgresRuntimeError::new(
            PostgresRuntimeErrorKind::BackupPathInvalid,
        ));
    }
    Ok(())
}

fn is_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        && !value.bytes().any(|byte| byte.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_ids_and_versions_are_strict() {
        assert!(is_lower_hex("0123456789abcdef0123456789abcdef", 32));
        assert!(!is_lower_hex("0123456789ABCDEF0123456789ABCDEF", 32));
        assert!(is_lower_hex(
            &random_hex_id().expect("random backup ID"),
            32
        ));
    }

    #[test]
    fn backup_manifest_rejects_unknown_schema() {
        let manifest = BackupManifest {
            schema_version: 2,
            backup_id: "a".repeat(32),
            kind: BackupKind::Manual,
            database_kind: BackupDatabaseKind::System,
            database_name: "yichen_system".to_owned(),
            postgres_version: POSTGRES_VERSION.to_owned(),
            application_version: "0.1.0".to_owned(),
            created_at_unix_ms: 1,
            dump_file: DUMP_FILE_NAME.to_owned(),
            dump_size_bytes: 1,
            dump_sha256: "b".repeat(64),
            migration_history_sha256: "c".repeat(64),
        };
        assert_eq!(
            validate_manifest(&manifest)
                .expect_err("schema must fail")
                .kind(),
            PostgresRuntimeErrorKind::BackupManifestInvalid
        );
    }
}
