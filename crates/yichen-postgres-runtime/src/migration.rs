use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::cluster::{PostgresRuntimeError, PostgresRuntimeErrorKind};
use crate::database::{DatabaseTarget, PostgresDatabaseCatalog};
use crate::process_command::{command_output_with_timeout, hidden_command, path_for_process};

const MIGRATION_LOCK_KEY: i64 = 90421017;
const MIGRATION_STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const MIGRATION_LOCK_CONFIGURATION_SQL: &str = r#"
SET statement_timeout = '0';
SET lock_timeout = '0';
SET idle_in_transaction_session_timeout = '30s';
"#;
const MIGRATION_APPLY_CONFIGURATION_SQL: &str = r#"
SET statement_timeout = '30s';
SET lock_timeout = '0';
SET idle_in_transaction_session_timeout = '30s';
"#;
const REGISTRY_BOOTSTRAP_SQL: &str = r#"
CREATE SCHEMA IF NOT EXISTS yichen_runtime;
CREATE TABLE IF NOT EXISTS yichen_runtime.schema_migrations (
    module_name text NOT NULL,
    version integer NOT NULL CHECK (version > 0),
    checksum character(64) NOT NULL,
    applied_at timestamp with time zone NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (module_name, version)
);
"#;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MigrationModuleId(String);

impl MigrationModuleId {
    pub fn new(value: impl Into<String>) -> Result<Self, PostgresRuntimeError> {
        let value = value.into();
        let valid = (3..=64).contains(&value.len())
            && value.contains('.')
            && value
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.')
            && value.split('.').all(|segment| !segment.is_empty());
        if !valid {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::MigrationSetInvalid,
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationDefinition {
    version: u32,
    sql: String,
    checksum: String,
}

/// SQL that surrounds one schema migration in the same transaction.
/// Hooks are for compatibility preparation that cannot be added
/// to an immutable, already released migration without changing its checksum.
/// They are never executed by [`PostgresDatabaseCatalog::migration_status`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationApplyHook {
    before_version: u32,
    sql: String,
    completion_sql: String,
}

impl MigrationApplyHook {
    pub fn new(before_version: u32, sql: impl Into<String>) -> Result<Self, PostgresRuntimeError> {
        let sql = sql.into();
        if before_version == 0 || !migration_sql_is_safe(&sql) {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::MigrationSetInvalid,
            ));
        }
        Ok(Self {
            before_version,
            sql,
            completion_sql: String::new(),
        })
    }

    /// Removes preparation guards before the migration transaction commits.
    pub fn with_completion_sql(
        mut self,
        sql: impl Into<String>,
    ) -> Result<Self, PostgresRuntimeError> {
        let sql = sql.into();
        if !migration_sql_is_safe(&sql) {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::MigrationSetInvalid,
            ));
        }
        self.completion_sql = sql;
        Ok(self)
    }

    #[must_use]
    pub const fn before_version(&self) -> u32 {
        self.before_version
    }
}

impl MigrationDefinition {
    pub fn new(version: u32, sql: impl Into<String>) -> Result<Self, PostgresRuntimeError> {
        let sql = sql.into();
        if version == 0 || !migration_sql_is_safe(&sql) {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::MigrationSetInvalid,
            ));
        }
        let checksum = format!("{:x}", Sha256::digest(sql.as_bytes()));
        Ok(Self {
            version,
            sql,
            checksum,
        })
    }

    #[must_use]
    pub const fn version(&self) -> u32 {
        self.version
    }

    #[must_use]
    pub fn checksum(&self) -> &str {
        &self.checksum
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationSet {
    module: MigrationModuleId,
    migrations: Vec<MigrationDefinition>,
    apply_hooks: Vec<MigrationApplyHook>,
    compatible_applied_definitions: Vec<MigrationDefinition>,
}

impl MigrationSet {
    pub fn new(
        module: MigrationModuleId,
        migrations: Vec<MigrationDefinition>,
    ) -> Result<Self, PostgresRuntimeError> {
        if migrations.is_empty()
            || migrations
                .iter()
                .enumerate()
                .any(|(index, migration)| migration.version != (index + 1) as u32)
        {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::MigrationSetInvalid,
            ));
        }
        Ok(Self {
            module,
            migrations,
            apply_hooks: Vec::new(),
            compatible_applied_definitions: Vec::new(),
        })
    }

    /// Accepts one explicitly retained historical definition per current version.
    /// Only already-applied history may use its checksum. Pending migrations
    /// always execute and record the current definition's own SQL and checksum.
    pub fn with_compatible_applied_definitions(
        mut self,
        mut definitions: Vec<MigrationDefinition>,
    ) -> Result<Self, PostgresRuntimeError> {
        definitions.sort_by_key(MigrationDefinition::version);
        let valid = definitions.iter().all(|historical| {
            usize::try_from(historical.version().saturating_sub(1))
                .ok()
                .and_then(|index| self.migrations.get(index))
                .is_some_and(|current| {
                    current.version() == historical.version()
                        && current.checksum() != historical.checksum()
                })
        }) && definitions
            .windows(2)
            .all(|pair| pair[0].version() != pair[1].version());
        if !valid {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::MigrationSetInvalid,
            ));
        }
        self.compatible_applied_definitions = definitions;
        Ok(self)
    }

    /// Attaches at most one compatibility hook to each migration version.
    /// A hook only runs when its target migration is pending.
    pub fn with_apply_hooks(
        mut self,
        mut apply_hooks: Vec<MigrationApplyHook>,
    ) -> Result<Self, PostgresRuntimeError> {
        apply_hooks.sort_by_key(MigrationApplyHook::before_version);
        let hooks_are_valid = apply_hooks.iter().all(|hook| {
            usize::try_from(hook.before_version.saturating_sub(1))
                .ok()
                .and_then(|index| self.migrations.get(index))
                .is_some_and(|migration| migration.version() == hook.before_version)
        }) && apply_hooks
            .windows(2)
            .all(|pair| pair[0].before_version != pair[1].before_version);
        if !hooks_are_valid {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::MigrationSetInvalid,
            ));
        }
        self.apply_hooks = apply_hooks;
        Ok(self)
    }

    #[must_use]
    pub fn module(&self) -> &MigrationModuleId {
        &self.module
    }

    #[must_use]
    pub fn migrations(&self) -> &[MigrationDefinition] {
        &self.migrations
    }

    #[must_use]
    pub fn compatible_applied_definitions(&self) -> &[MigrationDefinition] {
        &self.compatible_applied_definitions
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationApplyReport {
    pub module: MigrationModuleId,
    pub previous_version: u32,
    pub current_version: u32,
    pub applied_versions: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationStatus {
    pub module: MigrationModuleId,
    pub current_version: u32,
    pub target_version: u32,
    pub pending_versions: Vec<u32>,
}

impl MigrationStatus {
    #[must_use]
    pub fn needs_migration(&self) -> bool {
        !self.pending_versions.is_empty()
    }
}

impl PostgresDatabaseCatalog<'_> {
    pub fn migration_status(
        &self,
        target: &DatabaseTarget,
        set: &MigrationSet,
    ) -> Result<MigrationStatus, PostgresRuntimeError> {
        if !self.database_exists(target)? {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::DatabaseQueryFailed,
            ));
        }
        let applied = self.read_applied_migrations(target, set.module())?;
        validate_applied_history(&applied, set)?;
        let current_version = applied.keys().next_back().copied().unwrap_or(0);
        let pending_versions = set
            .migrations()
            .iter()
            .filter(|migration| migration.version() > current_version)
            .map(MigrationDefinition::version)
            .collect();
        Ok(MigrationStatus {
            module: set.module().clone(),
            current_version,
            target_version: set
                .migrations()
                .last()
                .map_or(0, MigrationDefinition::version),
            pending_versions,
        })
    }

    pub fn apply_migrations(
        &self,
        target: &DatabaseTarget,
        set: &MigrationSet,
    ) -> Result<MigrationApplyReport, PostgresRuntimeError> {
        if !self.database_exists(target)? {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::DatabaseQueryFailed,
            ));
        }
        // Keep one PostgreSQL session locked from registry bootstrap through the
        // final pending version. A separate psql process would escape this lock.
        let mut client = self.connect(target).map_err(|_| {
            PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationRegistryFailed)
        })?;
        client
            .batch_execute(MIGRATION_LOCK_CONFIGURATION_SQL)
            .map_err(|_| {
                PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationRegistryFailed)
            })?;
        client
            .query_one("SELECT pg_advisory_lock($1)", &[&MIGRATION_LOCK_KEY])
            .map_err(|_| {
                PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationRegistryFailed)
            })?;

        let result = self.apply_migrations_locked(&mut client, set);
        // Session teardown releases the lock even if the explicit unlock query fails.
        let _ = client.query_one("SELECT pg_advisory_unlock($1)", &[&MIGRATION_LOCK_KEY]);
        drop(client);
        result
    }

    fn apply_migrations_locked(
        &self,
        client: &mut postgres::Client,
        set: &MigrationSet,
    ) -> Result<MigrationApplyReport, PostgresRuntimeError> {
        {
            let mut transaction = client.transaction().map_err(|_| {
                PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationRegistryFailed)
            })?;
            transaction
                .batch_execute(REGISTRY_BOOTSTRAP_SQL)
                .map_err(|_| {
                    PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationRegistryFailed)
                })?;
            transaction.commit().map_err(|_| {
                PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationRegistryFailed)
            })?;
        }
        client
            .batch_execute(MIGRATION_APPLY_CONFIGURATION_SQL)
            .map_err(|_| {
                PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationRegistryFailed)
            })?;

        let applied = read_applied_migrations_from_client(client, set.module())?;
        validate_applied_history(&applied, set)?;
        let previous_version = applied.keys().next_back().copied().unwrap_or(0);
        let mut applied_versions = Vec::new();

        for migration in set
            .migrations()
            .iter()
            .filter(|migration| migration.version() > previous_version)
        {
            let version = i32::try_from(migration.version()).map_err(|_| {
                PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationSetInvalid)
            })?;
            let apply_hook = set
                .apply_hooks
                .iter()
                .find(|hook| hook.before_version == migration.version());
            let preparation_sql = apply_hook.map_or("", |hook| hook.sql.as_str());
            let mut transaction = client.transaction().map_err(|_| {
                PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationApplyFailed)
            })?;
            if !preparation_sql.is_empty() {
                transaction.batch_execute(preparation_sql).map_err(|_| {
                    PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationApplyFailed)
                })?;
            }
            transaction.batch_execute(&migration.sql).map_err(|_| {
                PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationApplyFailed)
            })?;
            if let Some(hook) = apply_hook.filter(|hook| !hook.completion_sql.is_empty()) {
                transaction
                    .batch_execute(&hook.completion_sql)
                    .map_err(|_| {
                        PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationApplyFailed)
                    })?;
            }
            let inserted = transaction
                .execute(
                    "INSERT INTO yichen_runtime.schema_migrations (module_name, version, checksum) VALUES ($1, $2, $3)",
                    &[&set.module().as_str(), &version, &migration.checksum()],
                )
                .map_err(|_| {
                    PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationApplyFailed)
                })?;
            if inserted != 1 {
                return Err(PostgresRuntimeError::new(
                    PostgresRuntimeErrorKind::MigrationApplyFailed,
                ));
            }
            transaction.commit().map_err(|_| {
                PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationApplyFailed)
            })?;
            applied_versions.push(migration.version());
        }

        Ok(MigrationApplyReport {
            module: set.module().clone(),
            previous_version,
            current_version: set
                .migrations()
                .last()
                .map_or(0, MigrationDefinition::version),
            applied_versions,
        })
    }

    fn read_applied_migrations(
        &self,
        target: &DatabaseTarget,
        module: &MigrationModuleId,
    ) -> Result<BTreeMap<u32, String>, PostgresRuntimeError> {
        if !self.migration_registry_exists(target)? {
            return Ok(BTreeMap::new());
        }
        let query = format!(
            "SELECT version || E'\\t' || checksum FROM yichen_runtime.schema_migrations WHERE module_name = '{}' ORDER BY version",
            module.as_str()
        );
        let mut command = self.psql_for_database(target);
        command
            .arg("--tuples-only")
            .arg("--no-align")
            .arg(format!("--command={query}"));
        let output =
            command_output_with_timeout(command, MIGRATION_STATUS_TIMEOUT).map_err(|error| {
                PostgresRuntimeError::io(
                    PostgresRuntimeErrorKind::MigrationRegistryFailed,
                    error.into_io_error(),
                )
            })?;
        if !output.status.success() {
            return Err(PostgresRuntimeError::process(
                PostgresRuntimeErrorKind::MigrationRegistryFailed,
                output.status.code(),
            ));
        }

        let mut applied = BTreeMap::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let Some((version, checksum)) = line.trim().split_once('\t') else {
                return Err(PostgresRuntimeError::new(
                    PostgresRuntimeErrorKind::MigrationRegistryFailed,
                ));
            };
            let version = version.parse::<u32>().map_err(|_| {
                PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationRegistryFailed)
            })?;
            if applied.insert(version, checksum.to_owned()).is_some() {
                return Err(PostgresRuntimeError::new(
                    PostgresRuntimeErrorKind::MigrationRegistryFailed,
                ));
            }
        }
        Ok(applied)
    }

    fn migration_registry_exists(
        &self,
        target: &DatabaseTarget,
    ) -> Result<bool, PostgresRuntimeError> {
        let mut command = self.psql_for_database(target);
        command
            .arg("--tuples-only")
            .arg("--no-align")
            .arg("--command=SELECT to_regclass('yichen_runtime.schema_migrations') IS NOT NULL");
        let output =
            command_output_with_timeout(command, MIGRATION_STATUS_TIMEOUT).map_err(|error| {
                PostgresRuntimeError::io(
                    PostgresRuntimeErrorKind::MigrationRegistryFailed,
                    error.into_io_error(),
                )
            })?;
        if !output.status.success() {
            return Err(PostgresRuntimeError::process(
                PostgresRuntimeErrorKind::MigrationRegistryFailed,
                output.status.code(),
            ));
        }
        match String::from_utf8_lossy(&output.stdout).trim() {
            "t" => Ok(true),
            "f" => Ok(false),
            _ => Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::MigrationRegistryFailed,
            )),
        }
    }

    fn psql_for_database(&self, target: &DatabaseTarget) -> std::process::Command {
        let mut command = hidden_command(path_for_process(&self.runtime_root.join("bin/psql.exe")));
        command
            .arg("--no-password")
            .arg("--host=127.0.0.1")
            .arg(format!("--port={}", self.port))
            .arg(format!("--username={}", self.credential.username()))
            .arg(format!("--dbname={}", target.database_name()))
            .env("PGPASSWORD", self.credential.expose_secret())
            .env_remove("PGPASSFILE")
            .stderr(Stdio::null());
        command
    }
}

fn read_applied_migrations_from_client(
    client: &mut postgres::Client,
    module: &MigrationModuleId,
) -> Result<BTreeMap<u32, String>, PostgresRuntimeError> {
    let rows = client
        .query(
            "SELECT version, checksum::text FROM yichen_runtime.schema_migrations WHERE module_name = $1 ORDER BY version",
            &[&module.as_str()],
        )
        .map_err(|_| {
            PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationRegistryFailed)
        })?;
    let mut applied = BTreeMap::new();
    for row in rows {
        let version = row.get::<_, i32>(0);
        let version = u32::try_from(version).map_err(|_| {
            PostgresRuntimeError::new(PostgresRuntimeErrorKind::MigrationRegistryFailed)
        })?;
        let checksum = row.get::<_, String>(1);
        if applied.insert(version, checksum).is_some() {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::MigrationRegistryFailed,
            ));
        }
    }
    Ok(applied)
}

fn validate_applied_history(
    applied: &BTreeMap<u32, String>,
    set: &MigrationSet,
) -> Result<(), PostgresRuntimeError> {
    for (version, checksum) in applied {
        let index = usize::try_from(version.saturating_sub(1)).unwrap_or(usize::MAX);
        let Some(expected) = set.migrations().get(index) else {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::MigrationDatabaseAhead,
            ));
        };
        let explicitly_compatible = set
            .compatible_applied_definitions()
            .iter()
            .any(|historical| {
                historical.version() == *version && historical.checksum() == checksum
            });
        if expected.version() != *version
            || (expected.checksum() != checksum && !explicitly_compatible)
        {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::MigrationHistoryMismatch,
            ));
        }
    }
    let count = u32::try_from(applied.len()).unwrap_or(u32::MAX);
    let expected_versions: Vec<u32> = (1..=count).collect();
    if applied.keys().copied().collect::<Vec<_>>() != expected_versions {
        return Err(PostgresRuntimeError::new(
            PostgresRuntimeErrorKind::MigrationHistoryMismatch,
        ));
    }
    Ok(())
}

fn migration_sql_is_safe(sql: &str) -> bool {
    if sql.trim().is_empty() || sql.contains('\0') {
        return false;
    }
    // Migration bodies may legitimately contain PL/pgSQL transaction-like
    // control words (`BEGIN`, `ROLLBACK TO`, ...). Only top-level SQL can
    // alter the migration runner's transaction boundary.  Mask dollar-quoted
    // bodies before the deliberately small top-level guard below.
    let top_level = mask_dollar_quoted_sql_bodies(sql);
    for line in top_level.lines() {
        if line.trim_start().starts_with('\\') {
            return false;
        }
    }
    let upper = top_level.to_ascii_uppercase();
    !upper.split(';').any(|statement| {
        let statement = statement.trim_start();
        statement.starts_with("BEGIN")
            || statement.starts_with("START TRANSACTION")
            || statement.starts_with("COMMIT")
            || statement.starts_with("ROLLBACK")
            || statement.starts_with("SAVEPOINT")
    })
}

fn mask_dollar_quoted_sql_bodies(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut masked = String::with_capacity(sql.len());
    let mut copy_start = 0_usize;
    let mut cursor = 0_usize;
    while cursor < bytes.len() {
        if bytes[cursor] != b'$' {
            cursor += 1;
            continue;
        }
        let mut tag_end = cursor + 1;
        while tag_end < bytes.len()
            && (bytes[tag_end].is_ascii_alphanumeric() || bytes[tag_end] == b'_')
        {
            tag_end += 1;
        }
        if tag_end >= bytes.len() || bytes[tag_end] != b'$' {
            cursor += 1;
            continue;
        }
        let delimiter = &sql[cursor..=tag_end];
        let body_start = tag_end + 1;
        let Some(relative_end) = sql[body_start..].find(delimiter) else {
            // Let the database reject an unmatched delimiter. It is not a
            // transaction-boundary bypass for this syntactic guard.
            cursor += 1;
            continue;
        };
        let body_end = body_start + relative_end + delimiter.len();
        masked.push_str(&sql[copy_start..cursor]);
        masked.extend(std::iter::repeat_n(' ', body_end - cursor));
        copy_start = body_end;
        cursor = body_end;
    }
    masked.push_str(&sql[copy_start..]);
    masked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_sets_require_contiguous_versions() {
        let module = MigrationModuleId::new("example.notes").expect("module");
        let first =
            MigrationDefinition::new(1, "CREATE TABLE notes(id bigint);").expect("migration");
        let third =
            MigrationDefinition::new(3, "ALTER TABLE notes ADD title text;").expect("migration");

        assert!(MigrationSet::new(module, vec![first, third]).is_err());
    }

    #[test]
    fn migration_checksum_changes_with_content() {
        let first =
            MigrationDefinition::new(1, "CREATE TABLE notes(id bigint);").expect("migration");
        let changed =
            MigrationDefinition::new(1, "CREATE TABLE notes(id integer);").expect("migration");

        assert_ne!(first.checksum(), changed.checksum());
        assert_eq!(first.checksum().len(), 64);
    }

    #[test]
    fn migration_rejects_psql_meta_and_transaction_control() {
        assert!(MigrationDefinition::new(1, "\\include other.sql").is_err());
        assert!(MigrationDefinition::new(1, "BEGIN; CREATE TABLE unsafe(id int);").is_err());
        assert!(MigrationDefinition::new(1, "CREATE TABLE safe(id int); COMMIT;").is_err());
        assert!(
            MigrationDefinition::new(1, "DO $$ BEGIN PERFORM 1; END $$;").is_ok(),
            "PL/pgSQL control words inside a dollar-quoted body are not transaction boundaries"
        );
        assert!(
            MigrationDefinition::new(1, "DO $$ BEGIN PERFORM 1; END $$; COMMIT;").is_err(),
            "top-level transaction control remains forbidden after a dollar-quoted body"
        );
    }

    #[test]
    fn migration_apply_hooks_are_scoped_to_existing_unique_versions() {
        let module = MigrationModuleId::new("example.notes").expect("module");
        let first =
            MigrationDefinition::new(1, "CREATE TABLE notes(id bigint);").expect("migration");
        let second =
            MigrationDefinition::new(2, "ALTER TABLE notes ADD title text;").expect("migration");
        let set = MigrationSet::new(module, vec![first, second]).expect("set");
        let first_hook = MigrationApplyHook::new(1, "SELECT 1;").expect("first hook");
        let duplicate_hook = MigrationApplyHook::new(1, "SELECT 2;").expect("duplicate hook");
        let unknown_hook = MigrationApplyHook::new(3, "SELECT 3;").expect("unknown hook");

        assert!(
            set.clone()
                .with_apply_hooks(vec![first_hook.clone()])
                .is_ok()
        );
        assert!(
            set.clone()
                .with_apply_hooks(vec![first_hook, duplicate_hook])
                .is_err()
        );
        assert!(set.with_apply_hooks(vec![unknown_hook]).is_err());
        assert!(MigrationApplyHook::new(0, "SELECT 1;").is_err());
        assert!(MigrationApplyHook::new(1, "BEGIN; SELECT 1;").is_err());
        assert!(
            MigrationApplyHook::new(1, "SELECT 1;")
                .expect("hook")
                .with_completion_sql("COMMIT;")
                .is_err()
        );
        assert!(
            MigrationApplyHook::new(1, "SELECT 1;")
                .expect("hook")
                .with_completion_sql("SELECT 2;")
                .is_ok()
        );
    }

    fn compatibility_fixture() -> (MigrationSet, MigrationDefinition) {
        let first = MigrationDefinition::new(1, "CREATE TABLE notes(id bigint);").unwrap();
        let current =
            MigrationDefinition::new(2, "ALTER TABLE notes ADD COLUMN body text;").unwrap();
        let historical =
            MigrationDefinition::new(2, "ALTER TABLE notes ADD COLUMN body varchar;").unwrap();
        let set = MigrationSet::new(
            MigrationModuleId::new("example.notes").unwrap(),
            vec![first, current],
        )
        .unwrap();
        (set, historical)
    }

    #[test]
    fn migration_compatible_applied_defaults_are_strict_and_only_explicit_history_is_accepted() {
        let (strict, historical) = compatibility_fixture();
        let applied = BTreeMap::from([
            (1, strict.migrations()[0].checksum().to_owned()),
            (2, historical.checksum().to_owned()),
        ]);
        assert_eq!(
            validate_applied_history(&applied, &strict)
                .unwrap_err()
                .kind(),
            PostgresRuntimeErrorKind::MigrationHistoryMismatch
        );
        assert!(strict.compatible_applied_definitions().is_empty());
        let compatible = strict
            .clone()
            .with_compatible_applied_definitions(vec![historical.clone()])
            .unwrap();
        validate_applied_history(&applied, &compatible).unwrap();
        let current = BTreeMap::from([
            (1, strict.migrations()[0].checksum().to_owned()),
            (2, strict.migrations()[1].checksum().to_owned()),
        ]);
        validate_applied_history(&current, &strict).unwrap();
        validate_applied_history(&current, &compatible).unwrap();
        assert_eq!(compatible.compatible_applied_definitions(), [historical]);
    }

    #[test]
    fn migration_compatible_applied_configuration_rejects_duplicate_unknown_version_and_current_hash()
     {
        let (set, historical) = compatibility_fixture();
        let another =
            MigrationDefinition::new(2, "ALTER TABLE notes ADD COLUMN body varchar(20);").unwrap();
        let future = MigrationDefinition::new(3, "SELECT 3;").unwrap();
        for definitions in [
            vec![historical.clone(), historical.clone()],
            vec![historical.clone(), another],
            vec![future],
            vec![set.migrations()[1].clone()],
        ] {
            assert_eq!(
                set.clone()
                    .with_compatible_applied_definitions(definitions)
                    .unwrap_err()
                    .kind(),
                PostgresRuntimeErrorKind::MigrationSetInvalid
            );
        }
        assert!(
            set.with_compatible_applied_definitions(vec![])
                .unwrap()
                .compatible_applied_definitions()
                .is_empty()
        );
    }

    #[test]
    fn migration_compatible_applied_history_still_rejects_unknown_hash_gaps_zero_and_ahead() {
        let (set, historical) = compatibility_fixture();
        let first = set.migrations()[0].checksum().to_owned();
        let compatible = set
            .with_compatible_applied_definitions(vec![historical.clone()])
            .unwrap();
        for (applied, expected) in [
            (
                BTreeMap::from([(1, first.clone()), (2, "unknown-checksum".into())]),
                PostgresRuntimeErrorKind::MigrationHistoryMismatch,
            ),
            (
                BTreeMap::from([(2, historical.checksum().to_owned())]),
                PostgresRuntimeErrorKind::MigrationHistoryMismatch,
            ),
            (
                BTreeMap::from([(0, first.clone())]),
                PostgresRuntimeErrorKind::MigrationHistoryMismatch,
            ),
            (
                BTreeMap::from([
                    (1, first),
                    (2, historical.checksum().to_owned()),
                    (3, "ahead".into()),
                ]),
                PostgresRuntimeErrorKind::MigrationDatabaseAhead,
            ),
        ] {
            assert_eq!(
                validate_applied_history(&applied, &compatible)
                    .unwrap_err()
                    .kind(),
                expected
            );
        }
    }

    #[test]
    fn migration_compatible_applied_definitions_preserve_current_body_checksum_and_hook_builder_order()
     {
        let (set, historical) = compatibility_fixture();
        let current = set.migrations()[1].clone();
        let hook = MigrationApplyHook::new(2, "SELECT 2;").unwrap();
        let first = set
            .clone()
            .with_apply_hooks(vec![hook.clone()])
            .unwrap()
            .with_compatible_applied_definitions(vec![historical.clone()])
            .unwrap();
        let second = set
            .with_compatible_applied_definitions(vec![historical.clone()])
            .unwrap()
            .with_apply_hooks(vec![hook])
            .unwrap();
        assert_eq!(first, second);
        assert_eq!(first.migrations()[1], current);
        assert_eq!(
            first.migrations()[1].sql,
            "ALTER TABLE notes ADD COLUMN body text;"
        );
        assert_eq!(
            first.migrations()[1].checksum(),
            format!("{:x}", Sha256::digest(first.migrations()[1].sql.as_bytes()))
        );
        assert_ne!(first.migrations()[1].checksum(), historical.checksum());
    }

    #[test]
    fn migration_compatible_applied_checksum_is_scoped_to_its_explicit_version() {
        let (set, historical) = compatibility_fixture();
        let first = set.migrations()[0].checksum().to_owned();
        let compatible = set
            .with_compatible_applied_definitions(vec![historical.clone()])
            .unwrap();
        let wrong_version = BTreeMap::from([(1, historical.checksum().to_owned())]);
        assert_eq!(
            validate_applied_history(&wrong_version, &compatible)
                .unwrap_err()
                .kind(),
            PostgresRuntimeErrorKind::MigrationHistoryMismatch
        );
        validate_applied_history(&BTreeMap::from([(1, first.clone())]), &compatible).unwrap();
        let other_module = MigrationSet::new(
            MigrationModuleId::new("another.notes").unwrap(),
            compatible.migrations().to_vec(),
        )
        .unwrap();
        assert_eq!(
            validate_applied_history(
                &BTreeMap::from([(1, first), (2, historical.checksum().to_owned())]),
                &other_module
            )
            .unwrap_err()
            .kind(),
            PostgresRuntimeErrorKind::MigrationHistoryMismatch
        );
    }
}
