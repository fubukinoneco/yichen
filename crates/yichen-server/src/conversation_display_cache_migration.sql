-- Receiver-local display projections are not conversation authority or AI input.
CREATE TABLE IF NOT EXISTS yichen_server.remote_human_display_cache (
    owner_principal_id text NOT NULL CHECK (owner_principal_id ~ '^[0-9a-f]{64}$'),
    source_kind text NOT NULL CHECK (source_kind IN ('personal', 'server')),
    source_namespace text NOT NULL CHECK (source_namespace ~ '^[0-9a-f]{64}$'),
    conversation_id text NOT NULL CHECK (conversation_id ~ '^[0-9a-f]{32}$'),
    messages_json text NOT NULL CHECK (octet_length(messages_json) <= 2097152),
    display_metadata_json text NOT NULL CHECK (octet_length(display_metadata_json) <= 1024),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    last_used_at_unix_ms bigint NOT NULL CHECK (last_used_at_unix_ms > 0),
    CHECK (octet_length(messages_json) + octet_length(display_metadata_json) <= 2097152),
    PRIMARY KEY (owner_principal_id, source_kind, source_namespace, conversation_id)
);
CREATE INDEX IF NOT EXISTS remote_human_display_cache_lru
    ON yichen_server.remote_human_display_cache (owner_principal_id, last_used_at_unix_ms);
