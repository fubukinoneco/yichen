ALTER TABLE unified_asset_staging ADD COLUMN retired_ms INTEGER NULL;
ALTER TABLE unified_asset_staging ADD COLUMN upload_operation_id TEXT NULL;
ALTER TABLE unified_asset_staging ADD COLUMN upload_intent_json TEXT NULL;
CREATE UNIQUE INDEX unified_asset_upload_operation
    ON unified_asset_staging(scope, upload_operation_id)
    WHERE upload_operation_id IS NOT NULL;

ALTER TABLE unified_asset_receiver_intakes ADD COLUMN disconnected_ms INTEGER NULL;
ALTER TABLE unified_asset_receiver_intakes ADD COLUMN last_progress_ms INTEGER NULL;
ALTER TABLE unified_asset_receiver_intakes ADD COLUMN manual_pause INTEGER NOT NULL DEFAULT 0;
ALTER TABLE unified_asset_receiver_intakes ADD COLUMN commit_requested_ms INTEGER NULL;
ALTER TABLE unified_asset_receiver_intakes ADD COLUMN retired_ms INTEGER NULL;

CREATE TABLE unified_asset_source_checkpoints (
    source_id TEXT NOT NULL,
    operation_id TEXT NOT NULL,
    transfer_id TEXT NOT NULL,
    descriptor_json TEXT NOT NULL,
    actor_json TEXT NOT NULL,
    request_sha256 TEXT NOT NULL,
    binding_json TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    PRIMARY KEY(source_id, operation_id),
    UNIQUE(source_id, transfer_id)
);
PRAGMA user_version=4;
