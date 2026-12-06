CREATE TABLE IF NOT EXISTS unified_asset_receiver_intakes (
    native_scope TEXT NOT NULL,
    source_id TEXT NOT NULL,
    operation_id TEXT NOT NULL,
    member TEXT NOT NULL,
    version TEXT NOT NULL,
    asset_json TEXT NOT NULL,
    native_device TEXT NOT NULL,
    storage_owner TEXT NOT NULL,
    staging_id TEXT NOT NULL,
    object_json TEXT NOT NULL,
    descriptor_json TEXT,
    context_json TEXT,
    acceptance_json TEXT,
    created_ms INTEGER NOT NULL,
    PRIMARY KEY (native_scope, source_id, operation_id)
);
PRAGMA user_version=3;
