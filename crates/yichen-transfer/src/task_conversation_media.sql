ALTER TABLE yichen_transfer.canonical_tasks
    DROP CONSTRAINT canonical_task_purpose_bounded,
    ADD CONSTRAINT canonical_task_purpose_bounded CHECK (
        purpose_json IS NULL OR octet_length(purpose_json::text) <=
        CASE purpose_json->>'kind'
            WHEN 'personal_appearance' THEN 4096
            WHEN 'conversation_media' THEN 8192
            ELSE 2048 END
    );
ALTER TABLE yichen_transfer.canonical_intakes
    DROP CONSTRAINT canonical_intake_purpose_bounded,
    ADD CONSTRAINT canonical_intake_purpose_bounded CHECK (
        purpose_json IS NULL OR octet_length(purpose_json::text) <=
        CASE purpose_json->>'kind'
            WHEN 'personal_appearance' THEN 4096
            WHEN 'conversation_media' THEN 8192
            ELSE 2048 END
    );
CREATE INDEX canonical_conversation_media_maintenance
 ON yichen_transfer.canonical_tasks(accepted_sequence)
 WHERE purpose_json->>'kind'='conversation_media' AND cache_retired_at_unix_ms IS NULL;
