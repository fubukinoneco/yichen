CREATE SCHEMA IF NOT EXISTS yichen_xingshi_migration;

CREATE TABLE yichen_xingshi_migration.operations (
    operation_id text PRIMARY KEY CHECK (operation_id ~ '^[0-9a-f]{64}$'),
    workspace_id text NOT NULL,
    owner_id text NOT NULL,
    principal_id text NOT NULL,
    device_id text NOT NULL,
    click_key text NOT NULL,
    captured_scope_sha256 text NOT NULL CHECK (captured_scope_sha256 ~ '^[0-9a-f]{64}$'),
    request_json jsonb NOT NULL CHECK (jsonb_typeof(request_json) = 'object'),
    phase text NOT NULL CHECK (phase IN ('registered', 'drafting', 'sealing', 'exported', 'uncertain', 'failed')),
    revision bigint NOT NULL CHECK (revision > 0),
    run_id text,
    state_json jsonb NOT NULL CHECK (jsonb_typeof(state_json) = 'object'),
    error_code text,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms > created_at_unix_ms),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    UNIQUE (workspace_id, owner_id, principal_id, device_id, click_key)
);

CREATE TABLE yichen_xingshi_migration.artifacts (
    operation_id text NOT NULL REFERENCES yichen_xingshi_migration.operations(operation_id),
    artifact_id text NOT NULL CHECK (artifact_id ~ '^[0-9a-f]{64}$'),
    role text NOT NULL CHECK (role IN ('material', 'guide', 'archive', 'encrypted_package')),
    entity_json jsonb NOT NULL CHECK (jsonb_typeof(entity_json) = 'object'),
    descriptor_json jsonb NOT NULL CHECK (jsonb_typeof(descriptor_json) = 'object'),
    status text NOT NULL CHECK (status IN ('pending', 'sealed', 'retired', 'cleanup_unresolved')),
    bytes bigint NOT NULL CHECK (bytes >= 0),
    sha256 text CHECK (sha256 IS NULL OR sha256 ~ '^[0-9a-f]{64}$'),
    PRIMARY KEY (operation_id, artifact_id)
);

CREATE TABLE yichen_xingshi_migration.export_receipts (
    operation_id text PRIMARY KEY REFERENCES yichen_xingshi_migration.operations(operation_id),
    package_id text NOT NULL UNIQUE CHECK (package_id ~ '^[0-9a-f]{64}$'),
    artifact_id text NOT NULL,
    receipt_json jsonb NOT NULL CHECK (jsonb_typeof(receipt_json) = 'object'),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    FOREIGN KEY (operation_id, artifact_id)
        REFERENCES yichen_xingshi_migration.artifacts(operation_id, artifact_id)
);
