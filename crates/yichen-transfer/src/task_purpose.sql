ALTER TABLE yichen_transfer.canonical_tasks
    ADD COLUMN purpose_json jsonb NULL,
    ADD CONSTRAINT canonical_task_purpose_bounded CHECK
        (purpose_json IS NULL OR octet_length(purpose_json::text) <= 2048);
ALTER TABLE yichen_transfer.canonical_intakes
    ADD COLUMN purpose_json jsonb NULL,
    ADD COLUMN preparation_json jsonb NULL,
    ADD CONSTRAINT canonical_intake_purpose_bounded CHECK
        (purpose_json IS NULL OR octet_length(purpose_json::text) <= 2048),
    ADD CONSTRAINT canonical_intake_preparation_bounded CHECK
        (preparation_json IS NULL OR octet_length(preparation_json::text) <= 16384);
