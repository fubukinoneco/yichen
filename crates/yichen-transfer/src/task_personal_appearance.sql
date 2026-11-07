ALTER TABLE yichen_transfer.canonical_tasks
    DROP CONSTRAINT canonical_task_purpose_bounded,
    ADD CONSTRAINT canonical_task_purpose_bounded CHECK (
        purpose_json IS NULL OR octet_length(purpose_json::text) <=
        CASE WHEN purpose_json->>'kind' = 'personal_appearance' THEN 4096 ELSE 2048 END
    );
ALTER TABLE yichen_transfer.canonical_intakes
    DROP CONSTRAINT canonical_intake_purpose_bounded,
    ADD CONSTRAINT canonical_intake_purpose_bounded CHECK (
        purpose_json IS NULL OR octet_length(purpose_json::text) <=
        CASE WHEN purpose_json->>'kind' = 'personal_appearance' THEN 4096 ELSE 2048 END
    );
