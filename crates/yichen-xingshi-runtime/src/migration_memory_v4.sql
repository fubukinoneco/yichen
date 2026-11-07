ALTER TABLE yichen_xingshi.formal_memory_records
    ADD COLUMN history_generation bigint NOT NULL DEFAULT 0 CHECK (history_generation >= 0);

CREATE TABLE yichen_xingshi.formal_memory_history_heads (
    workspace_id text PRIMARY KEY,
    active_generation bigint NOT NULL DEFAULT 0 CHECK (active_generation >= 0),
    maintenance_revision bigint NOT NULL DEFAULT 0 CHECK (maintenance_revision >= 0),
    pending_operation_id text,
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0)
);

CREATE TABLE yichen_xingshi.formal_memory_migration_candidates (
    workspace_id text NOT NULL,
    operation_id text NOT NULL CHECK (operation_id ~ '^[0-9a-f]{64}$'),
    candidate_sha256 text NOT NULL CHECK (candidate_sha256 ~ '^[0-9a-f]{64}$'),
    candidate_json jsonb NOT NULL,
    authorization_receipt_json jsonb NOT NULL,
    target_generation bigint NOT NULL CHECK (target_generation > 0),
    expected_source_count bigint NOT NULL CHECK (expected_source_count >= 0),
    status text NOT NULL CHECK (status IN ('preparing', 'handover_pending', 'journal_committed', 'active', 'aborted')),
    completion_information_id text NOT NULL,
    completion_final_hash text NOT NULL CHECK (completion_final_hash ~ '^[0-9a-f]{64}$'),
    completion_origin_m01_seq bigint,
    completion_journal_content_hash text,
    activation_receipt_json jsonb,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, operation_id),
    UNIQUE (workspace_id, target_generation)
);

CREATE TABLE yichen_xingshi.formal_memory_migration_sources (
    workspace_id text NOT NULL,
    operation_id text NOT NULL,
    source_ordinal bigint NOT NULL CHECK (source_ordinal >= 0),
    source_entry_id text NOT NULL,
    source_origin_m01_seq bigint NOT NULL CHECK (source_origin_m01_seq > 0),
    source_journal_content_hash text NOT NULL CHECK (source_journal_content_hash ~ '^[0-9a-f]{64}$'),
    source_information_id text NOT NULL,
    source_final_hash text NOT NULL CHECK (source_final_hash ~ '^[0-9a-f]{64}$'),
    target_information_id text NOT NULL,
    target_final_hash text NOT NULL CHECK (target_final_hash ~ '^[0-9a-f]{64}$'),
    target_origin_m01_seq bigint,
    target_journal_content_hash text,
    binding_sha256 text NOT NULL CHECK (binding_sha256 ~ '^[0-9a-f]{64}$'),
    PRIMARY KEY (workspace_id, operation_id, source_ordinal),
    UNIQUE (workspace_id, target_information_id),
    FOREIGN KEY (workspace_id, operation_id) REFERENCES yichen_xingshi.formal_memory_migration_candidates(workspace_id, operation_id)
);

CREATE FUNCTION yichen_xingshi.advance_formal_memory_maintenance_revision() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO yichen_xingshi.formal_memory_history_heads
        (workspace_id, maintenance_revision, updated_at_unix_ms)
    VALUES (OLD.workspace_id, 1, (extract(epoch FROM clock_timestamp()) * 1000)::bigint)
    ON CONFLICT (workspace_id) DO UPDATE SET
        maintenance_revision = yichen_xingshi.formal_memory_history_heads.maintenance_revision + 1,
        updated_at_unix_ms = EXCLUDED.updated_at_unix_ms;
    RETURN COALESCE(NEW, OLD);
END;
$$;

CREATE TRIGGER formal_memory_history_maintenance_revision
AFTER UPDATE OR DELETE ON yichen_xingshi.formal_memory_records
FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.advance_formal_memory_maintenance_revision();

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR UPDATE OR DELETE
ON yichen_xingshi.formal_memory_history_heads FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();
CREATE TRIGGER xingshi_backup_change AFTER INSERT OR UPDATE OR DELETE
ON yichen_xingshi.formal_memory_migration_candidates FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();
CREATE TRIGGER xingshi_backup_change AFTER INSERT OR UPDATE OR DELETE
ON yichen_xingshi.formal_memory_migration_sources FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.record_backup_change();
