-- Existing daily and direct writers continue to use this same temporary table.
ALTER TABLE yichen_xingshi.temporary_knowledge_records
    ADD COLUMN title text,
    ADD COLUMN internalized_revision bigint;

CREATE TABLE yichen_xingshi.formal_knowledge_records (
    workspace_id text NOT NULL,
    knowledge_id text NOT NULL,
    title text NOT NULL,
    content text NOT NULL,
    tags_json jsonb NOT NULL,
    revision bigint NOT NULL,
    created_at_unix_ms bigint NOT NULL,
    updated_at_unix_ms bigint NOT NULL,
    PRIMARY KEY (workspace_id, knowledge_id),
    CHECK (btrim(title) <> '' AND char_length(title) <= 2048),
    CHECK (btrim(content) <> '' AND char_length(content) <= 65536),
    CHECK (jsonb_typeof(tags_json) = 'array'),
    CHECK (revision > 0 AND created_at_unix_ms > 0 AND updated_at_unix_ms >= created_at_unix_ms)
);

CREATE TRIGGER xingshi_backup_change AFTER INSERT OR DELETE OR UPDATE
    ON yichen_xingshi.formal_knowledge_records FOR EACH ROW
    EXECUTE FUNCTION yichen_xingshi.record_backup_change();
