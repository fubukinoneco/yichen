use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use postgres::{Client, Config, NoTls};

use crate::cluster::{BootstrapCredential, PostgresRuntimeError, PostgresRuntimeErrorKind};
use crate::process_command::{
    command_output_with_timeout, command_status_with_timeout, hidden_command, path_for_process,
};

const SYSTEM_DATABASE_NAME: &str = "yichen_system";
const WORKSPACE_KEY_HEX_LENGTH: usize = 32;
const CATALOG_QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const DATABASE_CREATE_TIMEOUT: Duration = Duration::from_secs(20);
const DATABASE_DROP_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WorkspaceDatabaseKey(String);

impl WorkspaceDatabaseKey {
    pub fn new(value: impl Into<String>) -> Result<Self, PostgresRuntimeError> {
        let value = value.into();
        if value.len() != WORKSPACE_KEY_HEX_LENGTH
            || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
            || value.bytes().any(|byte| byte.is_ascii_uppercase())
        {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::DatabaseNameInvalid,
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DatabaseTargetKind {
    System,
    Workspace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatabaseTarget {
    database_name: String,
    kind: DatabaseTargetKind,
}

impl DatabaseTarget {
    #[must_use]
    pub fn system() -> Self {
        Self {
            database_name: SYSTEM_DATABASE_NAME.to_owned(),
            kind: DatabaseTargetKind::System,
        }
    }

    #[must_use]
    pub fn workspace(key: &WorkspaceDatabaseKey) -> Self {
        Self {
            database_name: format!("yichen_ws_{}", key.as_str()),
            kind: DatabaseTargetKind::Workspace,
        }
    }

    #[must_use]
    pub fn database_name(&self) -> &str {
        &self.database_name
    }

    #[must_use]
    pub const fn kind(&self) -> DatabaseTargetKind {
        self.kind
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DatabaseProvisionOutcome {
    Created,
    AlreadyExists,
}

pub struct PostgresDatabaseCatalog<'a> {
    pub(crate) runtime_root: &'a Path,
    pub(crate) port: u16,
    pub(crate) credential: &'a BootstrapCredential,
}

impl<'a> PostgresDatabaseCatalog<'a> {
    pub(crate) const fn new(
        runtime_root: &'a Path,
        port: u16,
        credential: &'a BootstrapCredential,
    ) -> Self {
        Self {
            runtime_root,
            port,
            credential,
        }
    }

    pub fn ensure_system_database(&self) -> Result<DatabaseProvisionOutcome, PostgresRuntimeError> {
        self.ensure_database(&DatabaseTarget::system())
    }

    pub fn ensure_workspace_database(
        &self,
        key: &WorkspaceDatabaseKey,
    ) -> Result<DatabaseProvisionOutcome, PostgresRuntimeError> {
        self.ensure_database(&DatabaseTarget::workspace(key))
    }

    /// Removes an uncommitted workspace database whose key was generated for a
    /// failed provisioning attempt. Callers must never use this for a committed
    /// workspace root.
    pub fn drop_uncommitted_workspace_database(
        &self,
        key: &WorkspaceDatabaseKey,
    ) -> Result<(), PostgresRuntimeError> {
        let target = DatabaseTarget::workspace(key);
        let mut command =
            hidden_command(path_for_process(&self.runtime_root.join("bin/dropdb.exe")));
        command
            .arg("--host=127.0.0.1")
            .arg(format!("--port={}", self.port))
            .arg(format!("--username={}", self.credential.username()))
            .arg("--maintenance-db=postgres")
            .arg("--if-exists")
            .arg("--force")
            .arg(target.database_name())
            .env("PGPASSWORD", self.credential.expose_secret())
            .env_remove("PGPASSFILE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let status =
            command_status_with_timeout(command, DATABASE_DROP_TIMEOUT).map_err(|error| {
                PostgresRuntimeError::io(
                    PostgresRuntimeErrorKind::DatabaseQueryFailed,
                    error.into_io_error(),
                )
            })?;
        if status.success() || !self.database_exists(&target)? {
            Ok(())
        } else {
            Err(PostgresRuntimeError::process(
                PostgresRuntimeErrorKind::DatabaseQueryFailed,
                status.code(),
            ))
        }
    }

    pub fn connect(&self, target: &DatabaseTarget) -> Result<Client, PostgresRuntimeError> {
        let mut config = Config::new();
        config
            .host("127.0.0.1")
            .port(self.port)
            .user(self.credential.username())
            .password(self.credential.expose_secret())
            .dbname(target.database_name())
            .connect_timeout(Duration::from_secs(3));
        let mut client = config.connect(NoTls).map_err(|_| {
            PostgresRuntimeError::new(PostgresRuntimeErrorKind::DatabaseQueryFailed)
        })?;
        client
            .batch_execute(
                "SET statement_timeout = '5s'; \
                 SET lock_timeout = '2s'; \
                 SET idle_in_transaction_session_timeout = '10s';",
            )
            .map_err(|_| {
                PostgresRuntimeError::new(PostgresRuntimeErrorKind::DatabaseQueryFailed)
            })?;
        Ok(client)
    }

    pub fn database_exists(&self, target: &DatabaseTarget) -> Result<bool, PostgresRuntimeError> {
        let database_name = target.database_name();
        debug_assert!(is_safe_database_name(database_name));
        let query = format!("SELECT count(*) FROM pg_database WHERE datname = '{database_name}'");
        let mut command = self.psql_command();
        command
            .arg("--dbname=postgres")
            .arg("--tuples-only")
            .arg("--no-align")
            .arg(format!("--command={query}"));
        let output =
            command_output_with_timeout(command, CATALOG_QUERY_TIMEOUT).map_err(|error| {
                PostgresRuntimeError::io(
                    PostgresRuntimeErrorKind::DatabaseQueryFailed,
                    error.into_io_error(),
                )
            })?;
        if !output.status.success() {
            return Err(PostgresRuntimeError::process(
                PostgresRuntimeErrorKind::DatabaseQueryFailed,
                output.status.code(),
            ));
        }
        match String::from_utf8_lossy(&output.stdout).trim() {
            "0" => Ok(false),
            "1" => Ok(true),
            _ => Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::DatabaseQueryFailed,
            )),
        }
    }

    fn ensure_database(
        &self,
        target: &DatabaseTarget,
    ) -> Result<DatabaseProvisionOutcome, PostgresRuntimeError> {
        if self.database_exists(target)? {
            return Ok(DatabaseProvisionOutcome::AlreadyExists);
        }

        let mut command = hidden_command(path_for_process(
            &self.runtime_root.join("bin/createdb.exe"),
        ));
        command
            .arg("--host=127.0.0.1")
            .arg(format!("--port={}", self.port))
            .arg(format!("--username={}", self.credential.username()))
            .arg("--maintenance-db=postgres")
            .arg("--template=template0")
            .arg("--encoding=UTF8")
            .arg(target.database_name())
            .env("PGPASSWORD", self.credential.expose_secret())
            .env_remove("PGPASSFILE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let status =
            command_status_with_timeout(command, DATABASE_CREATE_TIMEOUT).map_err(|error| {
                PostgresRuntimeError::io(
                    PostgresRuntimeErrorKind::DatabaseCreateFailed,
                    error.into_io_error(),
                )
            })?;
        if status.success() {
            return Ok(DatabaseProvisionOutcome::Created);
        }
        if self.database_exists(target)? {
            return Ok(DatabaseProvisionOutcome::AlreadyExists);
        }
        Err(PostgresRuntimeError::process(
            PostgresRuntimeErrorKind::DatabaseCreateFailed,
            status.code(),
        ))
    }

    fn psql_command(&self) -> std::process::Command {
        let mut command = hidden_command(path_for_process(&self.runtime_root.join("bin/psql.exe")));
        command
            .arg("--no-password")
            .arg("--host=127.0.0.1")
            .arg(format!("--port={}", self.port))
            .arg(format!("--username={}", self.credential.username()))
            .env("PGPASSWORD", self.credential.expose_secret())
            .env_remove("PGPASSFILE")
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        command
    }
}

fn is_safe_database_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_keys_are_fixed_lowercase_hex() {
        let key = WorkspaceDatabaseKey::new("0123456789abcdef0123456789abcdef")
            .expect("valid workspace key");
        assert_eq!(
            DatabaseTarget::workspace(&key).database_name(),
            "yichen_ws_0123456789abcdef0123456789abcdef"
        );
        assert!(WorkspaceDatabaseKey::new("short").is_err());
        assert!(WorkspaceDatabaseKey::new("0123456789ABCDEF0123456789ABCDEF").is_err());
        assert!(WorkspaceDatabaseKey::new("';drop_database_______________").is_err());
    }

    #[test]
    fn system_database_name_is_fixed_and_safe() {
        let target = DatabaseTarget::system();
        assert_eq!(target.database_name(), SYSTEM_DATABASE_NAME);
        assert!(is_safe_database_name(target.database_name()));
    }
}
