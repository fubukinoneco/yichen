#![forbid(unsafe_code)]

use yichen_postgres_runtime::{
    MigrationDefinition, MigrationModuleId, MigrationSet, PostgresRuntimeError,
};

const JOURNAL_MIGRATION_SQL: &str = r#"
CREATE SCHEMA IF NOT EXISTS yichen_journal;
CREATE TABLE IF NOT EXISTS yichen_journal.entries (
    entry_id text PRIMARY KEY,
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 256),
    body text NOT NULL,
    body_format text NOT NULL CHECK (body_format IN ('plain_text', 'markdown')),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    revision bigint NOT NULL CHECK (revision > 0)
);
CREATE INDEX IF NOT EXISTS journal_entries_updated_idx
ON yichen_journal.entries (updated_at_unix_ms DESC, entry_id DESC);
"#;

const JOURNAL_DELETE_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_journal.entries
ADD COLUMN IF NOT EXISTS deleted_at_unix_ms bigint;
CREATE INDEX IF NOT EXISTS journal_entries_visible_updated_idx
ON yichen_journal.entries (updated_at_unix_ms DESC, entry_id DESC)
WHERE deleted_at_unix_ms IS NULL;
"#;

pub fn journal_migration_set() -> Result<MigrationSet, PostgresRuntimeError> {
    MigrationSet::new(
        MigrationModuleId::new("yichen.journal")?,
        vec![
            MigrationDefinition::new(1, JOURNAL_MIGRATION_SQL)?,
            MigrationDefinition::new(2, JOURNAL_DELETE_MIGRATION_SQL)?,
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_journal_migration_versions_remain_1_and_2() {
        let set = journal_migration_set().expect("migration");
        assert_eq!(set.module().as_str(), "yichen.journal");
        assert_eq!(
            set.migrations()
                .iter()
                .map(MigrationDefinition::version)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
    }
}
