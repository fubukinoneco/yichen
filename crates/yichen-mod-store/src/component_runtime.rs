//! Installed component code and admission records belong to the existing store.
//! None of these records authorize native execution without the desktop owner.

mod model;
mod store;

pub use model::*;

#[cfg(all(test, windows))]
mod modstore_v4_fixture;
#[cfg(test)]
mod real_postgres_tests;
#[cfg(test)]
mod tests;

pub(super) const RUNTIME_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_mod_store.component_runtime_pending (
    pending_id text PRIMARY KEY,
    owner_person_id text NOT NULL,
    workspace_id text NOT NULL,
    provider_id text NOT NULL,
    component_id text NOT NULL,
    component_version text NOT NULL,
    zip_sha256 text NOT NULL CHECK (zip_sha256 ~ '^[0-9a-f]{64}$'),
    zip_size_bytes bigint NOT NULL CHECK (zip_size_bytes BETWEEN 1 AND 67108864),
    zip_bytes bytea NOT NULL CHECK (octet_length(zip_bytes) BETWEEN 1 AND 67108864),
    version_digest text NOT NULL CHECK (version_digest ~ '^[0-9a-f]{64}$'),
    material_json text NOT NULL CHECK (octet_length(material_json) BETWEEN 1 AND 1048576),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0)
);
CREATE TABLE IF NOT EXISTS yichen_mod_store.component_runtime_reviews (
    review_id text PRIMARY KEY,
    pending_id text NOT NULL REFERENCES yichen_mod_store.component_runtime_pending(pending_id),
    owner_person_id text NOT NULL,
    workspace_id text NOT NULL,
    zip_sha256 text NOT NULL CHECK (zip_sha256 ~ '^[0-9a-f]{64}$'),
    version_digest text NOT NULL CHECK (version_digest ~ '^[0-9a-f]{64}$'),
    permissions_digest text NOT NULL CHECK (permissions_digest ~ '^[0-9a-f]{64}$'),
    task_ref text NOT NULL,
    execution_ref text NOT NULL,
    report_ref text NOT NULL,
    evidence_json text NOT NULL CHECK (octet_length(evidence_json) BETWEEN 1 AND 1048576),
    evidence_sha256 text NOT NULL CHECK (evidence_sha256 ~ '^[0-9a-f]{64}$'),
    reviewed_at_unix_ms bigint NOT NULL CHECK (reviewed_at_unix_ms > 0),
    UNIQUE (pending_id, review_id),
    UNIQUE (owner_person_id, workspace_id, execution_ref)
);
CREATE TABLE IF NOT EXISTS yichen_mod_store.component_runtime_review_materials (
    review_id text PRIMARY KEY,
    pending_id text NOT NULL REFERENCES yichen_mod_store.component_runtime_pending(pending_id),
    owner_person_id text NOT NULL,
    workspace_id text NOT NULL,
    execution_ref text NOT NULL,
    material_json text NOT NULL CHECK (octet_length(material_json) BETWEEN 1 AND 1048576),
    material_sha256 text NOT NULL CHECK (material_sha256 ~ '^[0-9a-f]{64}$'),
    collected_at_unix_ms bigint NOT NULL CHECK (collected_at_unix_ms > 0),
    UNIQUE (owner_person_id, workspace_id, execution_ref)
);
CREATE TABLE IF NOT EXISTS yichen_mod_store.component_runtime_confirmations (
    confirmation_id text PRIMARY KEY,
    review_id text NOT NULL REFERENCES yichen_mod_store.component_runtime_reviews(review_id),
    owner_person_id text NOT NULL,
    workspace_id text NOT NULL,
    confirmation_json text NOT NULL CHECK (octet_length(confirmation_json) BETWEEN 1 AND 1048576),
    confirmation_sha256 text NOT NULL CHECK (confirmation_sha256 ~ '^[0-9a-f]{64}$'),
    confirmed_at_unix_ms bigint NOT NULL CHECK (confirmed_at_unix_ms > 0)
);
CREATE TABLE IF NOT EXISTS yichen_mod_store.component_runtime_owners (
    component_id text PRIMARY KEY,
    owner_person_id text NOT NULL,
    workspace_id text NOT NULL,
    provider_id text NOT NULL,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0)
);
CREATE TABLE IF NOT EXISTS yichen_mod_store.component_runtime_blobs (
    sha256 text PRIMARY KEY CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    size_bytes bigint NOT NULL CHECK (size_bytes BETWEEN 0 AND 8388608),
    bytes bytea NOT NULL CHECK (octet_length(bytes) <= 8388608),
    CHECK (size_bytes = octet_length(bytes))
);
CREATE TABLE IF NOT EXISTS yichen_mod_store.component_runtime_versions (
    component_id text NOT NULL REFERENCES yichen_mod_store.component_runtime_owners(component_id),
    component_version text NOT NULL,
    version_digest text NOT NULL CHECK (version_digest ~ '^[0-9a-f]{64}$'),
    zip_sha256 text NOT NULL CHECK (zip_sha256 ~ '^[0-9a-f]{64}$'),
    material_json text NOT NULL CHECK (octet_length(material_json) BETWEEN 1 AND 1048576),
    review_id text NOT NULL REFERENCES yichen_mod_store.component_runtime_reviews(review_id),
    confirmation_id text NOT NULL REFERENCES yichen_mod_store.component_runtime_confirmations(confirmation_id),
    granted_features_json text NOT NULL CHECK (octet_length(granted_features_json) <= 262144),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    PRIMARY KEY (component_id, component_version)
);
CREATE TABLE IF NOT EXISTS yichen_mod_store.component_runtime_version_members (
    component_id text NOT NULL,
    component_version text NOT NULL,
    member_path text NOT NULL,
    blob_sha256 text NOT NULL REFERENCES yichen_mod_store.component_runtime_blobs(sha256),
    PRIMARY KEY (component_id, component_version, member_path),
    FOREIGN KEY (component_id, component_version)
        REFERENCES yichen_mod_store.component_runtime_versions(component_id, component_version)
);
CREATE TABLE IF NOT EXISTS yichen_mod_store.component_runtime_heads (
    component_id text PRIMARY KEY REFERENCES yichen_mod_store.component_runtime_owners(component_id),
    component_version text NOT NULL,
    generation bigint NOT NULL CHECK (generation > 0),
    admission_state text NOT NULL CHECK (admission_state IN
        ('active', 'draining_disable', 'draining_uninstall', 'disabled', 'uninstalled')),
    changed_at_unix_ms bigint NOT NULL CHECK (changed_at_unix_ms > 0),
    FOREIGN KEY (component_id, component_version)
        REFERENCES yichen_mod_store.component_runtime_versions(component_id, component_version)
);
CREATE TABLE IF NOT EXISTS yichen_mod_store.component_runtime_source_state (
    singleton smallint PRIMARY KEY CHECK (singleton = 1),
    generation bigint NOT NULL CHECK (generation >= 0)
);
INSERT INTO yichen_mod_store.component_runtime_source_state(singleton, generation)
    VALUES (1, 0) ON CONFLICT (singleton) DO NOTHING;
CREATE TABLE IF NOT EXISTS yichen_mod_store.component_runtime_activations (
    activation_id text PRIMARY KEY,
    component_id text NOT NULL,
    component_version text NOT NULL,
    version_digest text NOT NULL CHECK (version_digest ~ '^[0-9a-f]{64}$'),
    generation bigint NOT NULL CHECK (generation > 0),
    confirmation_id text NOT NULL REFERENCES yichen_mod_store.component_runtime_confirmations(confirmation_id),
    activated_at_unix_ms bigint NOT NULL CHECK (activated_at_unix_ms > 0),
    FOREIGN KEY (component_id, component_version)
        REFERENCES yichen_mod_store.component_runtime_versions(component_id, component_version)
);
CREATE TABLE IF NOT EXISTS yichen_mod_store.component_runtime_pins (
    pin_id text PRIMARY KEY,
    component_id text NOT NULL,
    component_version text NOT NULL,
    version_digest text NOT NULL CHECK (version_digest ~ '^[0-9a-f]{64}$'),
    owner_person_id text NOT NULL,
    workspace_id text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('instance', 'task', 'handoff')),
    host_session_ref text NOT NULL,
    session_ref text NOT NULL,
    lifecycle text NOT NULL CHECK (lifecycle IN ('live', 'finalized', 'abandoned_unknown')),
    parent_pin_id text REFERENCES yichen_mod_store.component_runtime_pins(pin_id),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    closed_at_unix_ms bigint,
    abandoned_at_unix_ms bigint,
    settlement_json text CHECK (octet_length(settlement_json) <= 1048576),
    settlement_sha256 text CHECK (settlement_sha256 ~ '^[0-9a-f]{64}$'),
    CHECK ((closed_at_unix_ms IS NULL AND settlement_json IS NULL AND settlement_sha256 IS NULL)
        OR (closed_at_unix_ms > 0 AND settlement_json IS NOT NULL AND settlement_sha256 IS NOT NULL)),
    CHECK ((lifecycle = 'live' AND closed_at_unix_ms IS NULL AND abandoned_at_unix_ms IS NULL)
        OR (lifecycle = 'finalized' AND closed_at_unix_ms IS NOT NULL AND abandoned_at_unix_ms IS NULL)
        OR (lifecycle = 'abandoned_unknown' AND closed_at_unix_ms IS NULL AND abandoned_at_unix_ms > 0)),
    FOREIGN KEY (component_id, component_version)
        REFERENCES yichen_mod_store.component_runtime_versions(component_id, component_version)
);
CREATE INDEX IF NOT EXISTS component_runtime_open_pins_idx
    ON yichen_mod_store.component_runtime_pins(component_id, component_version)
    WHERE lifecycle = 'live';
"#;
