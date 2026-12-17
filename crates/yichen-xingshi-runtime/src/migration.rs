use yichen_postgres_runtime::{MigrationDefinition, MigrationModuleId, MigrationSet};

use crate::{XingshiFormalError, XingshiFormalErrorKind};

const XINGSHI_FORMAL_FRESH_SCHEMA_SQL: &str = include_str!("fresh_schema.sql");
const XINGSHI_CHANNEL_IDENTITIES_V2_SQL: &str = include_str!("channel_identities_v2.sql");

const XINGSHI_DIRECT_BUSINESS_PERSON_V3_SQL: &str = include_str!("direct_business_person_v3.sql");
const XINGSHI_MEMORY_MIGRATION_V4_SQL: &str = include_str!("migration_memory_v4.sql");
const XINGSHI_MEMORY_PAYLOAD_V5_SQL: &str = include_str!("formal_memory_payload_v5.sql");
const XINGSHI_CHAIN_CALIBRATION_V6_SQL: &str = include_str!("formal_chain_calibration_v6.sql");
const XINGSHI_KNOWLEDGE_V7_SQL: &str = include_str!("knowledge_v7.sql");
const XINGSHI_KNOWLEDGE_EXTENSIONS_V8_SQL: &str = include_str!("knowledge_v8.sql");

pub const XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION: u32 = 8;

pub fn xingshi_formal_migration_set() -> Result<MigrationSet, XingshiFormalError> {
    MigrationSet::new(
        MigrationModuleId::new("yichen.xingshi.formal")
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?,
        vec![
            MigrationDefinition::new(1, XINGSHI_FORMAL_FRESH_SCHEMA_SQL)
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?,
            MigrationDefinition::new(2, XINGSHI_CHANNEL_IDENTITIES_V2_SQL)
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?,
            MigrationDefinition::new(3, XINGSHI_DIRECT_BUSINESS_PERSON_V3_SQL)
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?,
            MigrationDefinition::new(4, XINGSHI_MEMORY_MIGRATION_V4_SQL)
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?,
            MigrationDefinition::new(5, XINGSHI_MEMORY_PAYLOAD_V5_SQL)
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?,
            MigrationDefinition::new(6, XINGSHI_CHAIN_CALIBRATION_V6_SQL)
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?,
            MigrationDefinition::new(7, XINGSHI_KNOWLEDGE_V7_SQL)
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?,
            MigrationDefinition::new(8, XINGSHI_KNOWLEDGE_EXTENSIONS_V8_SQL)
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?,
        ],
    )
    .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_fresh_schema_and_additive_channel_identity_migration() {
        let set = xingshi_formal_migration_set().expect("migration set");
        assert_eq!(XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION, 8);
        assert_eq!(set.migrations().len(), 8);
        assert_eq!(set.migrations()[0].version(), 1);
        assert_eq!(set.migrations()[1].version(), 2);
        assert_eq!(set.migrations()[2].version(), 3);
        assert_eq!(set.migrations()[3].version(), 4);
        assert_eq!(set.migrations()[4].version(), 5);
        assert_eq!(set.migrations()[5].version(), 6);
        assert_eq!(set.migrations()[6].version(), 7);
        assert_eq!(set.migrations()[7].version(), 8);
        assert!(XINGSHI_DIRECT_BUSINESS_PERSON_V3_SQL.contains("'direct_business'"));
        assert!(XINGSHI_CHANNEL_IDENTITIES_V2_SQL.contains("ADD COLUMN channel_identities_json"));
        assert!(
            !XINGSHI_CHANNEL_IDENTITIES_V2_SQL.contains("objective_identity_attributes_json <>")
        );
    }

    #[test]
    fn fresh_schema_has_only_current_long_task_contracts() {
        for required in [
            "xingshi.default.formal.v2.long_task",
            "'daily_event'::text",
            "'daily_cognition_and_temporary_knowledge'::text",
            "'daily_relationship_and_organization'::text",
            "'weekly_journal'::text",
            "'monthly_journal'::text",
            "'yearly_journal'::text",
            "'monthly_backup'::text",
            "'weekly_journal_write'::text",
            "'contribution_commit'::text",
            "'proposal_validated'::text",
        ] {
            assert!(
                XINGSHI_FORMAL_FRESH_SCHEMA_SQL.contains(required),
                "fresh schema is missing current contract {required}"
            );
        }

        for retired in [
            "cognition_query_plans",
            "cognition_related_inputs",
            "daily_cognition_query_plan",
            "daily_self_reflection",
            "self_reflection_checked",
            "weekly_review",
            "weekly_branch_cognition",
            "xingshi.default.formal.v1.no_knowledge",
            "CREATE TABLE yichen_xingshi.system_log_entries",
            "person_key text",
            "legacy_fields_json",
        ] {
            assert!(
                !XINGSHI_FORMAL_FRESH_SCHEMA_SQL.contains(retired),
                "fresh schema still exposes retired contract {retired}"
            );
        }
    }

    #[test]
    fn fresh_schema_does_not_mutate_an_existing_database() {
        for retired_statement in [
            "\nALTER TABLE",
            "\nDROP TABLE",
            "\nDROP CONSTRAINT",
            "\nUPDATE yichen_xingshi.",
            "\nINSERT INTO yichen_xingshi.",
        ] {
            assert!(
                !XINGSHI_FORMAL_FRESH_SCHEMA_SQL.contains(retired_statement),
                "fresh schema contains existing-database mutation {retired_statement}"
            );
        }
    }

    #[test]
    fn fresh_schema_keeps_current_durable_capabilities() {
        for required in [
            "CREATE TABLE yichen_xingshi.formal_runs",
            "CREATE TABLE yichen_xingshi.formal_steps",
            "CREATE TABLE yichen_xingshi.formal_staged_commit_payloads",
            "CREATE TABLE yichen_xingshi.cognition_revision_ledger",
            "CREATE TABLE yichen_xingshi.relationship_person_edges",
            "relationship_account_bindings_workspace_record_person_fkey",
            "CREATE TABLE yichen_xingshi.formal_memory_revisions",
            "CREATE TABLE yichen_xingshi.organizer_plans",
            "CREATE TABLE yichen_xingshi.organizer_plan_run_bindings",
            "CREATE TABLE yichen_xingshi.backup_change_ledger",
            "CREATE TABLE yichen_xingshi.incremental_backup_cursors",
            "CREATE TABLE yichen_xingshi.restore_receipts",
            "CREATE TABLE yichen_xingshi.row_restore_receipts",
            "CREATE FUNCTION yichen_xingshi.record_backup_change()",
            "CREATE FUNCTION yichen_xingshi.ensure_formal_memory_partition",
        ] {
            assert!(
                XINGSHI_FORMAL_FRESH_SCHEMA_SQL.contains(required),
                "fresh schema is missing durable capability {required}"
            );
        }
    }

    #[test]
    fn calibration_relaxes_only_the_six_previously_nonempty_source_constraints() {
        for table in [
            "cognition_records", "temporary_knowledge_records", "relationship_records",
            "relationship_person_edges", "social_organizations", "social_organization_memberships",
        ] {
            let prefix = format!("CONSTRAINT {table}_source_refs_json_check CHECK (");
            let check = XINGSHI_FORMAL_FRESH_SCHEMA_SQL.split_once(&prefix).expect("source constraint")
                .1.lines().next().expect("constraint line");
            assert!(check.contains("jsonb_typeof(source_refs_json) = 'array'::text"));
            assert!(check.contains("jsonb_array_length"), "{table} changed immutable v1 SQL");
            assert!(XINGSHI_CHAIN_CALIBRATION_V6_SQL.contains(&format!(
                "ALTER TABLE yichen_xingshi.{table}\n    DROP CONSTRAINT {table}_source_refs_json_check,\n    ADD CONSTRAINT {table}_source_refs_json_check\n        CHECK (jsonb_typeof(source_refs_json) = 'array'::text);"
            )));
        }
        assert_eq!(XINGSHI_CHAIN_CALIBRATION_V6_SQL.matches("ALTER TABLE").count(), 6);
        assert!(!XINGSHI_CHAIN_CALIBRATION_V6_SQL.contains("event_records"));
        assert!(XINGSHI_FORMAL_FRESH_SCHEMA_SQL.contains(
            "CONSTRAINT event_records_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text AND jsonb_array_length(source_refs_json) > 0)"
        ));
        for table in ["weekly_journals", "monthly_journals", "yearly_journals"] {
            assert!(XINGSHI_FORMAL_FRESH_SCHEMA_SQL.contains(&format!(
                "CONSTRAINT {table}_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text)"
            )));
            assert!(!XINGSHI_CHAIN_CALIBRATION_V6_SQL.contains(table));
        }
        assert!(!XINGSHI_MEMORY_MIGRATION_V4_SQL.contains("xingshi_formal_memory_history_start_idx"));
        assert!(XINGSHI_CHAIN_CALIBRATION_V6_SQL.contains(
            "CREATE INDEX xingshi_formal_memory_history_start_idx\nON yichen_xingshi.formal_memory_records\n    (workspace_id, history_generation, experienced_at_unix_ms, memory_id);"
        ));
    }
}
