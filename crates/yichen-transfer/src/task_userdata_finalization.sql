ALTER TABLE yichen_transfer.canonical_tasks
    ADD COLUMN userdata_finalization_json jsonb NULL
    CHECK (userdata_finalization_json IS NULL OR
        (jsonb_typeof(userdata_finalization_json) = 'object' AND
         octet_length(userdata_finalization_json::text) <= 1024));
