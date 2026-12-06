CREATE TABLE IF NOT EXISTS unified_asset_staging (
    staging_id TEXT PRIMARY KEY,
    scope TEXT NOT NULL,
    member TEXT NOT NULL,
    version TEXT NOT NULL,
    asset_json TEXT NOT NULL,
    native_device TEXT NOT NULL,
    storage_owner TEXT NOT NULL,
    object_json TEXT NOT NULL,
    descriptor_json TEXT NULL,
    context_json TEXT NULL,
    created_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS unified_asset_chunks (
    staging_id TEXT NOT NULL,
    offset INTEGER NOT NULL CHECK(offset>=0),
    length INTEGER NOT NULL CHECK(length>0 AND length<=1048576),
    sha256 TEXT NOT NULL,
    authenticated_sha256 TEXT NULL,
    bytes BLOB NOT NULL,
    PRIMARY KEY(staging_id,offset),
    FOREIGN KEY(staging_id) REFERENCES unified_asset_staging(staging_id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS unified_asset_receipts (
    source_id TEXT NOT NULL,
    transfer_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    descriptor_json TEXT NOT NULL,
    actor_json TEXT NOT NULL,
    storage_owner TEXT NOT NULL,
    receipt_json TEXT NOT NULL,
    PRIMARY KEY(source_id,transfer_id)
);
PRAGMA user_version=2;
