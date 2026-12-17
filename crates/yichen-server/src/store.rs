use std::error::Error;
use std::fmt;
use std::sync::Mutex;

use postgres::Client;
use yichen_postgres_runtime::{
    MigrationApplyHook, MigrationDefinition, MigrationModuleId, MigrationSet, PostgresRuntimeError,
};

const CONVERSATION_SCOPE_MIGRATION_SQL: &str = include_str!("conversation_scope_migration.sql");
const CONVERSATION_GROUP_RECEIPTS_MIGRATION_SQL: &str =
    include_str!("conversation_group_receipts_migration.sql");
const CONVERSATION_PDI_RELAY_MIGRATION_SQL: &str = include_str!("conversation_pdi_relay_migration.sql");
const CONVERSATION_MEDIA_MIGRATION_SQL: &str = include_str!("conversation_media_migration.sql");

const MIGRATION_SQL: &str = r#"
CREATE SCHEMA IF NOT EXISTS yichen_server;
CREATE TABLE IF NOT EXISTS yichen_server.workspaces (
    workspace_id character(32) PRIMARY KEY,
    server_id character(32) NOT NULL UNIQUE,
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    server_public_key character(64) NOT NULL,
    tls_certificate_sha256 character(64) NOT NULL,
    license_expires_at_unix_ms bigint NOT NULL CHECK (license_expires_at_unix_ms > 0),
    state text NOT NULL CHECK (state IN ('provisioning', 'active')),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    activated_at_unix_ms bigint,
    CHECK ((state = 'active') = (activated_at_unix_ms IS NOT NULL))
);
CREATE TABLE IF NOT EXISTS yichen_server.owners (
    workspace_id character(32) PRIMARY KEY
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    person_id character(64) NOT NULL,
    identity_public_key character(64) NOT NULL,
    device_id character(32) NOT NULL,
    device_public_key character(64) NOT NULL,
    bound_at_unix_ms bigint NOT NULL CHECK (bound_at_unix_ms > 0)
);
CREATE TABLE IF NOT EXISTS yichen_server.registration_entry_secrets (
    workspace_id character(32) PRIMARY KEY
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    salt_hex character(32) NOT NULL,
    secret_hash_hex character(64) NOT NULL,
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0)
);
CREATE TABLE IF NOT EXISTS yichen_server.registration_applications (
    application_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    server_id character(32) NOT NULL,
    person_id character(64) NOT NULL,
    identity_public_key character(64) NOT NULL,
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    device_id character(32) NOT NULL,
    device_public_key character(64) NOT NULL,
    device_name text NOT NULL CHECK (char_length(device_name) BETWEEN 1 AND 128),
    device_type text NOT NULL CHECK (device_type IN ('desktop', 'laptop', 'phone', 'tablet', 'server')),
    device_license_base64 text NOT NULL CHECK (char_length(device_license_base64) BETWEEN 1 AND 98304),
    client_note text,
    status text NOT NULL CHECK (status IN ('submitted', 'pending_review', 'approved', 'rejected', 'expired', 'withdrawn')),
    request_fingerprint character(64) NOT NULL,
    submitted_at_unix_ms bigint NOT NULL CHECK (submitted_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms > submitted_at_unix_ms),
    CHECK (client_note IS NULL OR char_length(client_note) <= 512)
);
CREATE UNIQUE INDEX IF NOT EXISTS registration_open_device_unique
    ON yichen_server.registration_applications(workspace_id, person_id, device_id)
    WHERE status IN ('submitted', 'pending_review');
CREATE TABLE IF NOT EXISTS yichen_server.registration_security_events (
    event_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    event_kind text NOT NULL CHECK (event_kind IN ('rate_limited', 'secret_rejected', 'invalid_application', 'accepted')),
    source_key_hash character(64) NOT NULL,
    outcome text NOT NULL CHECK (char_length(outcome) BETWEEN 1 AND 128),
    occurred_at_unix_ms bigint NOT NULL CHECK (occurred_at_unix_ms > 0)
);
CREATE TABLE IF NOT EXISTS yichen_server.members (
    member_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    server_id character(32) NOT NULL,
    person_id character(64) NOT NULL,
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    role text NOT NULL CHECK (role IN ('owner', 'member')),
    status text NOT NULL CHECK (status IN ('active', 'suspended', 'removed')),
    group_ids_json text NOT NULL,
    policy_generation bigint NOT NULL CHECK (policy_generation > 0),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0)
);
CREATE UNIQUE INDEX IF NOT EXISTS members_active_person_unique
    ON yichen_server.members(workspace_id, person_id)
    WHERE status = 'active';
CREATE TABLE IF NOT EXISTS yichen_server.member_devices (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    member_id character(32) NOT NULL
        REFERENCES yichen_server.members(member_id) ON DELETE CASCADE,
    device_id character(32) NOT NULL,
    device_public_key character(64) NOT NULL,
    device_name text NOT NULL CHECK (char_length(device_name) BETWEEN 1 AND 128),
    device_type text NOT NULL CHECK (device_type IN ('desktop', 'laptop', 'phone', 'tablet', 'server')),
    status text NOT NULL CHECK (status IN ('allowed', 'revoked')),
    added_at_unix_ms bigint NOT NULL CHECK (added_at_unix_ms > 0),
    revoked_at_unix_ms bigint,
    PRIMARY KEY (member_id, device_id),
    CHECK ((status = 'revoked') = (revoked_at_unix_ms IS NOT NULL))
);
CREATE TABLE IF NOT EXISTS yichen_server.member_cards (
    card_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    member_id character(32) NOT NULL
        REFERENCES yichen_server.members(member_id) ON DELETE CASCADE,
    person_id character(64) NOT NULL,
    device_id character(32) NOT NULL,
    card_json text NOT NULL,
    issued_at_unix_ms bigint NOT NULL CHECK (issued_at_unix_ms > 0),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms > issued_at_unix_ms)
);
CREATE TABLE IF NOT EXISTS yichen_server.short_sessions (
    session_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    server_id character(32) NOT NULL,
    member_id character(32) NOT NULL
        REFERENCES yichen_server.members(member_id) ON DELETE CASCADE,
    person_id character(64) NOT NULL,
    device_id character(32) NOT NULL,
    policy_generation bigint NOT NULL CHECK (policy_generation > 0),
    state text NOT NULL CHECK (state IN ('active', 'expired', 'revoked')),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    last_seen_at_unix_ms bigint NOT NULL CHECK (last_seen_at_unix_ms >= created_at_unix_ms),
    idle_expires_at_unix_ms bigint NOT NULL CHECK (idle_expires_at_unix_ms > last_seen_at_unix_ms),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms >= idle_expires_at_unix_ms)
);
CREATE INDEX IF NOT EXISTS short_sessions_member_active_idx
    ON yichen_server.short_sessions(workspace_id, member_id, device_id)
    WHERE state = 'active';
CREATE TABLE IF NOT EXISTS yichen_server.policy_state (
    workspace_id character(32) PRIMARY KEY
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    policy_generation bigint NOT NULL CHECK (policy_generation > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0)
);
CREATE TABLE IF NOT EXISTS yichen_server.user_groups (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    group_id text NOT NULL CHECK (group_id ~ '^[a-z0-9_]{1,64}$'),
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    system_group boolean NOT NULL,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, group_id)
);
CREATE TABLE IF NOT EXISTS yichen_server.member_group_memberships (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    member_id character(32) NOT NULL
        REFERENCES yichen_server.members(member_id) ON DELETE CASCADE,
    group_id text NOT NULL,
    PRIMARY KEY (workspace_id, member_id, group_id),
    FOREIGN KEY (workspace_id, group_id)
        REFERENCES yichen_server.user_groups(workspace_id, group_id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS yichen_server.visibility_rules (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    target_kind text NOT NULL CHECK (target_kind IN (
        'fixed_module', 'component', 'resource_folder', 'forum_board',
        'repository', 'service_shortcut'
    )),
    target_id text NOT NULL CHECK (char_length(target_id) BETWEEN 1 AND 128),
    allowed_group_ids_json text NOT NULL,
    policy_generation bigint NOT NULL CHECK (policy_generation > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, target_kind, target_id)
);
CREATE TABLE IF NOT EXISTS yichen_server.published_services (
    service_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    short_code text NOT NULL CHECK (short_code ~ '^[A-Za-z0-9_-]{1,32}$'),
    short_code_normalized text NOT NULL CHECK (short_code_normalized ~ '^[a-z0-9_-]{1,32}$'),
    description text NOT NULL CHECK (char_length(description) BETWEEN 1 AND 512),
    upstream_scheme text NOT NULL CHECK (upstream_scheme IN ('http', 'https')),
    upstream_host text NOT NULL CHECK (char_length(upstream_host) BETWEEN 1 AND 255),
    upstream_port integer NOT NULL CHECK (upstream_port BETWEEN 1 AND 65535),
    upstream_base_path text NOT NULL CHECK (char_length(upstream_base_path) BETWEEN 1 AND 256),
    enabled boolean NOT NULL,
    health_state text NOT NULL CHECK (
        health_state IN ('unknown', 'available', 'unreachable', 'disabled', 'degraded')
    ),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    UNIQUE (workspace_id, short_code_normalized)
);
CREATE INDEX IF NOT EXISTS published_services_workspace_idx
    ON yichen_server.published_services(workspace_id, enabled, short_code_normalized);
CREATE TABLE IF NOT EXISTS yichen_server.forum_settings (
    workspace_id character(32) PRIMARY KEY
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    enabled boolean NOT NULL DEFAULT true,
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0)
);
CREATE TABLE IF NOT EXISTS yichen_server.forum_boards (
    board_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 80),
    description text NOT NULL CHECK (char_length(description) BETWEEN 1 AND 512),
    state text NOT NULL CHECK (state IN ('visible', 'deleted_pending_review', 'removed')),
    sort_order integer NOT NULL,
    merged_into_board_id character(32),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms)
);
CREATE INDEX IF NOT EXISTS forum_boards_workspace_idx
    ON yichen_server.forum_boards(workspace_id, sort_order, board_id);
CREATE TABLE IF NOT EXISTS yichen_server.forum_tags (
    tag_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    label text NOT NULL CHECK (char_length(label) BETWEEN 1 AND 32),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    UNIQUE (workspace_id, label)
);
CREATE TABLE IF NOT EXISTS yichen_server.forum_threads (
    thread_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    board_id character(32) NOT NULL
        REFERENCES yichen_server.forum_boards(board_id) ON DELETE RESTRICT,
    author_member_id character(32) NOT NULL
        REFERENCES yichen_server.members(member_id) ON DELETE RESTRICT,
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 120),
    state text NOT NULL CHECK (state IN ('visible', 'deleted_pending_review', 'removed')),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    last_reply_at_unix_ms bigint NOT NULL CHECK (last_reply_at_unix_ms >= created_at_unix_ms),
    reply_count bigint NOT NULL CHECK (reply_count >= 0)
);
CREATE INDEX IF NOT EXISTS forum_threads_board_idx
    ON yichen_server.forum_threads(workspace_id, board_id, last_reply_at_unix_ms DESC);
CREATE TABLE IF NOT EXISTS yichen_server.forum_thread_tags (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    thread_id character(32) NOT NULL
        REFERENCES yichen_server.forum_threads(thread_id) ON DELETE CASCADE,
    tag_id character(32) NOT NULL
        REFERENCES yichen_server.forum_tags(tag_id) ON DELETE CASCADE,
    PRIMARY KEY (thread_id, tag_id)
);
CREATE TABLE IF NOT EXISTS yichen_server.forum_posts (
    post_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    thread_id character(32) NOT NULL
        REFERENCES yichen_server.forum_threads(thread_id) ON DELETE CASCADE,
    parent_post_id character(32),
    quote_post_id character(32),
    author_member_id character(32) NOT NULL
        REFERENCES yichen_server.members(member_id) ON DELETE RESTRICT,
    body_text text NOT NULL CHECK (char_length(body_text) BETWEEN 1 AND 20000),
    resource_quotes_json text NOT NULL,
    state text NOT NULL CHECK (state IN ('visible', 'deleted_pending_review', 'removed')),
    revision bigint NOT NULL CHECK (revision > 0),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    edited_at_unix_ms bigint,
    deleted_at_unix_ms bigint,
    CHECK (edited_at_unix_ms IS NULL OR edited_at_unix_ms >= created_at_unix_ms),
    CHECK (deleted_at_unix_ms IS NULL OR deleted_at_unix_ms >= created_at_unix_ms)
);
CREATE INDEX IF NOT EXISTS forum_posts_thread_idx
    ON yichen_server.forum_posts(workspace_id, thread_id, created_at_unix_ms, post_id);
CREATE TABLE IF NOT EXISTS yichen_server.forum_trash (
    trash_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    target_kind text NOT NULL CHECK (target_kind IN ('thread', 'post')),
    target_id character(32) NOT NULL,
    requested_by_member_id character(32) NOT NULL,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    reviewed_at_unix_ms bigint,
    review_state text NOT NULL CHECK (review_state IN ('pending', 'confirmed', 'restored'))
);
"#;

const SECURITY_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_server.registration_entry_secrets
    ADD COLUMN hash_algorithm text NOT NULL DEFAULT 'sha256_v1'
    CHECK (hash_algorithm IN ('sha256_v1', 'argon2id_v1'));
CREATE TABLE yichen_server.member_device_interactions (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    member_id character(32) NOT NULL,
    device_id character(32) NOT NULL,
    last_successful_interaction_at_unix_ms bigint NOT NULL
        CHECK (last_successful_interaction_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, member_id, device_id),
    FOREIGN KEY (member_id, device_id)
        REFERENCES yichen_server.member_devices(member_id, device_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS registration_pending_workspace_idx
    ON yichen_server.registration_applications(workspace_id, submitted_at_unix_ms)
    WHERE status = 'pending_review';
CREATE INDEX IF NOT EXISTS short_sessions_workspace_seen_idx
    ON yichen_server.short_sessions(workspace_id, member_id, device_id, last_seen_at_unix_ms DESC);
"#;

const CONTENT_EXPORT_MIGRATION_SQL: &str = r#"
CREATE TABLE yichen_server.workspace_content_exports (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    content_id text NOT NULL CHECK (char_length(content_id) BETWEEN 1 AND 128),
    enabled boolean NOT NULL,
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, content_id)
);
"#;

const SERVER_ACCESS_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_server.workspaces
    ALTER COLUMN license_expires_at_unix_ms DROP NOT NULL;
ALTER TABLE yichen_server.workspaces
    DROP CONSTRAINT IF EXISTS workspaces_license_expires_at_unix_ms_check;
ALTER TABLE yichen_server.workspaces
    ADD CONSTRAINT workspaces_license_expiry_v2_check
    CHECK (license_expires_at_unix_ms IS NULL OR license_expires_at_unix_ms > created_at_unix_ms);

CREATE TABLE yichen_server.registration_policy (
    workspace_id character(32) PRIMARY KEY
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    revision bigint NOT NULL CHECK (revision > 0),
    password_required boolean NOT NULL,
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0)
);
CREATE TABLE yichen_server.registration_fields (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    field_id text NOT NULL CHECK (field_id ~ '^[a-z0-9_]{1,64}$'),
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 80),
    description text NOT NULL CHECK (char_length(description) <= 512),
    required boolean NOT NULL,
    input_kind text NOT NULL CHECK (input_kind IN ('short_text', 'long_text')),
    sort_order integer NOT NULL CHECK (sort_order BETWEEN 0 AND 65535),
    PRIMARY KEY (workspace_id, field_id),
    UNIQUE (workspace_id, sort_order, field_id)
);
ALTER TABLE yichen_server.registration_applications
    ADD COLUMN registration_policy_revision bigint;
ALTER TABLE yichen_server.registration_applications
    ADD CONSTRAINT registration_application_policy_revision_check
    CHECK (registration_policy_revision IS NULL OR registration_policy_revision > 0);
CREATE TABLE yichen_server.registration_application_answers (
    application_id character(32) NOT NULL
        REFERENCES yichen_server.registration_applications(application_id) ON DELETE CASCADE,
    field_id text NOT NULL CHECK (field_id ~ '^[a-z0-9_]{1,64}$'),
    title_snapshot text NOT NULL CHECK (char_length(title_snapshot) BETWEEN 1 AND 80),
    answer_text text NOT NULL CHECK (char_length(answer_text) <= 2000),
    PRIMARY KEY (application_id, field_id)
);

CREATE TABLE yichen_server.server_roles (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    role_id text NOT NULL CHECK (role_id ~ '^[a-z0-9_]{1,64}$'),
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    role_kind text NOT NULL CHECK (role_kind IN (
        'core_administrator', 'administrator', 'member', 'custom'
    )),
    role_rank integer NOT NULL CHECK (role_rank BETWEEN 1 AND 65535),
    system_role boolean NOT NULL,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    PRIMARY KEY (workspace_id, role_id)
);

INSERT INTO yichen_server.policy_state (workspace_id, policy_generation, updated_at_unix_ms)
SELECT workspace_id, 1, created_at_unix_ms FROM yichen_server.workspaces
ON CONFLICT (workspace_id) DO NOTHING;
INSERT INTO yichen_server.registration_policy (
    workspace_id, revision, password_required, updated_at_unix_ms
)
SELECT w.workspace_id, 1, (s.workspace_id IS NOT NULL), w.created_at_unix_ms
FROM yichen_server.workspaces w
LEFT JOIN yichen_server.registration_entry_secrets s ON s.workspace_id = w.workspace_id
ON CONFLICT (workspace_id) DO NOTHING;
INSERT INTO yichen_server.registration_fields (
    workspace_id, field_id, title, description, required, input_kind, sort_order
)
SELECT workspace_id, 'user_nickname', '用户昵称：', '用于服务器内显示的名称', true, 'short_text', 10
FROM yichen_server.workspaces
ON CONFLICT (workspace_id, field_id) DO NOTHING;
INSERT INTO yichen_server.registration_fields (
    workspace_id, field_id, title, description, required, input_kind, sort_order
)
SELECT workspace_id, 'application_reason', '申请原因：', '说明申请加入此服务器的原因', true, 'long_text', 20
FROM yichen_server.workspaces
ON CONFLICT (workspace_id, field_id) DO NOTHING;

INSERT INTO yichen_server.server_roles (
    workspace_id, role_id, display_name, role_kind, role_rank, system_role,
    created_at_unix_ms, updated_at_unix_ms
)
SELECT workspace_id, 'core_administrator', '核心管理员', 'core_administrator', 300, true,
       created_at_unix_ms, created_at_unix_ms
FROM yichen_server.workspaces
UNION ALL
SELECT workspace_id, 'administrator', '管理员', 'administrator', 200, true,
       created_at_unix_ms, created_at_unix_ms
FROM yichen_server.workspaces
UNION ALL
SELECT workspace_id, 'member', '普通用户', 'member', 100, true,
       created_at_unix_ms, created_at_unix_ms
FROM yichen_server.workspaces
ON CONFLICT (workspace_id, role_id) DO NOTHING;
INSERT INTO yichen_server.user_groups (
    workspace_id, group_id, display_name, system_group,
    created_at_unix_ms, updated_at_unix_ms
)
SELECT workspace_id, role_id, display_name, system_role,
       created_at_unix_ms, updated_at_unix_ms
FROM yichen_server.server_roles
ON CONFLICT (workspace_id, group_id) DO NOTHING;

ALTER TABLE yichen_server.members DROP CONSTRAINT IF EXISTS members_role_check;
ALTER TABLE yichen_server.members
    ADD CONSTRAINT members_role_v2_check
    CHECK (role IN ('owner', 'core_administrator', 'administrator', 'member', 'custom'));
ALTER TABLE yichen_server.members
    ADD COLUMN primary_role_id text NOT NULL DEFAULT 'member';
ALTER TABLE yichen_server.members
    ADD CONSTRAINT members_primary_role_fk
    FOREIGN KEY (workspace_id, primary_role_id)
    REFERENCES yichen_server.server_roles(workspace_id, role_id) ON DELETE RESTRICT;

ALTER TABLE yichen_server.workspace_content_exports
    ADD COLUMN allowed_role_ids_json text NOT NULL
    DEFAULT '["administrator","core_administrator","member"]';
"#;

const DEFAULT_FORUM_MIGRATION_SQL: &str = r#"
INSERT INTO yichen_server.forum_settings (workspace_id, enabled, updated_at_unix_ms)
SELECT workspace_id, true, created_at_unix_ms
FROM yichen_server.workspaces
ON CONFLICT (workspace_id) DO NOTHING;

INSERT INTO yichen_server.forum_boards (
    board_id, workspace_id, display_name, description, state, sort_order,
    merged_into_board_id, created_at_unix_ms, updated_at_unix_ms
)
SELECT workspace_id, workspace_id, '综合讨论', '服务器默认讨论版块',
       'visible', 10, NULL, created_at_unix_ms, created_at_unix_ms
FROM yichen_server.workspaces
ON CONFLICT (board_id) DO NOTHING;

INSERT INTO yichen_server.visibility_rules (
    workspace_id, target_kind, target_id, allowed_group_ids_json,
    policy_generation, updated_at_unix_ms
)
SELECT w.workspace_id, 'forum_board', w.workspace_id, '["all_members"]',
       p.policy_generation, w.created_at_unix_ms
FROM yichen_server.workspaces w
JOIN yichen_server.policy_state p ON p.workspace_id = w.workspace_id
ON CONFLICT (workspace_id, target_kind, target_id) DO NOTHING;
"#;

const REMOTE_CAPABILITY_REPLAY_MIGRATION_SQL: &str = r#"
CREATE TABLE yichen_server.remote_capability_replays (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    member_id character(32) NOT NULL
        REFERENCES yichen_server.members(member_id) ON DELETE CASCADE,
    idempotency_key character(32) NOT NULL
        CHECK (idempotency_key ~ '^[0-9a-f]{32}$'),
    request_fingerprint character(64) NOT NULL
        CHECK (request_fingerprint ~ '^[0-9a-f]{64}$'),
    operation text NOT NULL
        CHECK (operation = 'workspace.capability.invoke'),
    result_json text NOT NULL
        CHECK (octet_length(result_json) BETWEEN 2 AND 131072),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms > created_at_unix_ms),
    PRIMARY KEY (workspace_id, member_id, idempotency_key)
);
CREATE INDEX remote_capability_replays_expiry_idx
    ON yichen_server.remote_capability_replays(expires_at_unix_ms);
"#;

const SESSION_CAPABILITY_MIGRATION_SQL: &str = r#"
CREATE TABLE yichen_server.session_capabilities (
    session_id character(32) PRIMARY KEY
        REFERENCES yichen_server.short_sessions(session_id) ON DELETE CASCADE,
    capabilities_json text NOT NULL CHECK (octet_length(capabilities_json) BETWEEN 4 AND 4096),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0)
);
"#;

const ROLE_PERMISSION_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_server.visibility_rules
    RENAME COLUMN allowed_group_ids_json TO allowed_role_ids_json;

UPDATE yichen_server.visibility_rules AS rule
SET allowed_role_ids_json = COALESCE(
    (
        SELECT jsonb_agg(entry.role_id ORDER BY entry.role_id)::text
        FROM (
            SELECT DISTINCT requested.role_id
            FROM jsonb_array_elements_text(rule.allowed_role_ids_json::jsonb)
                AS requested(role_id)
            JOIN yichen_server.server_roles AS role
              ON role.workspace_id = rule.workspace_id
             AND role.role_id = requested.role_id
        ) AS entry
    ),
    '["administrator","core_administrator","member"]'
);
"#;

// Legacy server databases created before the formal owner workspace projection did not
// have the all-members group. The owner-principal repair path must be able to attach the
// real owner member without weakening the existing role model.
const OWNER_PRINCIPAL_SUPPORT_MIGRATION_SQL: &str = r#"
INSERT INTO yichen_server.user_groups (
    workspace_id, group_id, display_name, system_group,
    created_at_unix_ms, updated_at_unix_ms
)
SELECT workspace_id, 'all_members', '全部成员', true,
       created_at_unix_ms, created_at_unix_ms
FROM yichen_server.workspaces
ON CONFLICT (workspace_id, group_id) DO NOTHING;
"#;

const SERVER_CONVERSATION_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_server.members
    ADD CONSTRAINT members_workspace_member_unique UNIQUE (workspace_id, member_id);
CREATE TABLE yichen_server.conversation_workspace_sequences (
    workspace_id character(32) PRIMARY KEY
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    last_event_sequence bigint NOT NULL DEFAULT 0 CHECK (last_event_sequence >= 0)
);
CREATE TABLE yichen_server.conversation_threads (
    thread_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    thread_kind text NOT NULL CHECK (thread_kind IN ('public_room', 'direct')),
    direct_member_low_id character(32),
    direct_member_high_id character(32),
    latest_thread_sequence bigint NOT NULL DEFAULT 0 CHECK (latest_thread_sequence >= 0),
    latest_workspace_event_sequence bigint NOT NULL DEFAULT 0
        CHECK (latest_workspace_event_sequence >= 0),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CHECK (
        (thread_kind = 'public_room'
            AND direct_member_low_id IS NULL AND direct_member_high_id IS NULL)
        OR
        (thread_kind = 'direct'
            AND direct_member_low_id IS NOT NULL AND direct_member_high_id IS NOT NULL
            AND direct_member_low_id < direct_member_high_id)
    ),
    CHECK ((latest_thread_sequence = 0) = (latest_workspace_event_sequence = 0)),
    UNIQUE (workspace_id, thread_id),
    FOREIGN KEY (workspace_id, direct_member_low_id)
        REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE RESTRICT,
    FOREIGN KEY (workspace_id, direct_member_high_id)
        REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE RESTRICT
);
CREATE UNIQUE INDEX conversation_public_room_unique
    ON yichen_server.conversation_threads(workspace_id)
    WHERE thread_kind = 'public_room';
CREATE UNIQUE INDEX conversation_direct_pair_unique
    ON yichen_server.conversation_threads(
        workspace_id, direct_member_low_id, direct_member_high_id
    ) WHERE thread_kind = 'direct';
CREATE INDEX conversation_threads_activity_idx
    ON yichen_server.conversation_threads(
        workspace_id, latest_workspace_event_sequence DESC, thread_id
    );
CREATE TABLE yichen_server.conversation_messages (
    message_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    thread_id character(32) NOT NULL,
    author_member_id character(32) NOT NULL,
    author_display_name text NOT NULL CHECK (char_length(author_display_name) BETWEEN 1 AND 128),
    author_role_id text NOT NULL CHECK (author_role_id ~ '^[a-z0-9_]{1,64}$'),
    author_role_label text NOT NULL CHECK (char_length(author_role_label) BETWEEN 1 AND 128),
    reply_to_message_id character(32),
    body_text text NOT NULL CHECK (char_length(body_text) BETWEEN 1 AND 4000),
    thread_sequence bigint NOT NULL CHECK (thread_sequence > 0),
    workspace_event_sequence bigint NOT NULL CHECK (workspace_event_sequence > 0),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    UNIQUE (thread_id, thread_sequence),
    UNIQUE (workspace_id, workspace_event_sequence),
    UNIQUE (workspace_id, message_id),
    UNIQUE (thread_id, message_id),
    FOREIGN KEY (workspace_id, thread_id)
        REFERENCES yichen_server.conversation_threads(workspace_id, thread_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, author_member_id)
        REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE RESTRICT,
    FOREIGN KEY (workspace_id, reply_to_message_id)
        REFERENCES yichen_server.conversation_messages(workspace_id, message_id) ON DELETE RESTRICT,
    FOREIGN KEY (thread_id, reply_to_message_id)
        REFERENCES yichen_server.conversation_messages(thread_id, message_id) ON DELETE RESTRICT
);
CREATE INDEX conversation_messages_thread_idx
    ON yichen_server.conversation_messages(thread_id, thread_sequence DESC);
CREATE TABLE yichen_server.conversation_read_cursors (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    thread_id character(32) NOT NULL,
    member_id character(32) NOT NULL,
    last_read_thread_sequence bigint NOT NULL CHECK (last_read_thread_sequence >= 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    PRIMARY KEY (thread_id, member_id),
    FOREIGN KEY (workspace_id, thread_id)
        REFERENCES yichen_server.conversation_threads(workspace_id, thread_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, member_id)
        REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE CASCADE
);
CREATE INDEX conversation_read_member_idx
    ON yichen_server.conversation_read_cursors(workspace_id, member_id, thread_id);
CREATE TABLE yichen_server.conversation_presence (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    member_id character(32) NOT NULL,
    presence_state text NOT NULL CHECK (
        presence_state IN ('available', 'focusing', 'busy', 'away')
    ),
    status_text text NOT NULL CHECK (char_length(status_text) <= 80),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms > updated_at_unix_ms),
    PRIMARY KEY (workspace_id, member_id),
    FOREIGN KEY (workspace_id, member_id)
        REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE CASCADE
);
CREATE INDEX conversation_presence_expiry_idx
    ON yichen_server.conversation_presence(workspace_id, expires_at_unix_ms);
"#;

const SERVER_CONVERSATION_SETTINGS_MIGRATION_SQL: &str = r#"
CREATE TABLE yichen_server.conversation_settings (
    workspace_id character(32) PRIMARY KEY
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    public_history_visibility text NOT NULL CHECK (
        public_history_visibility IN ('all_active_members')
    ),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0)
);
INSERT INTO yichen_server.conversation_settings (
    workspace_id, public_history_visibility, updated_at_unix_ms
)
SELECT workspace_id, 'all_active_members', created_at_unix_ms
FROM yichen_server.workspaces;
"#;

const SERVER_CONVERSATION_PIXEL_ROOM_PRESENCE_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_server.conversation_presence
    ADD COLUMN pixel_room_x_per_mille smallint,
    ADD COLUMN pixel_room_y_per_mille smallint,
    ADD COLUMN pixel_room_activity text,
    ADD COLUMN pixel_room_furniture_id text,
    ADD CONSTRAINT conversation_presence_pixel_room_projection_valid CHECK (
        (
            pixel_room_x_per_mille IS NULL
            AND pixel_room_y_per_mille IS NULL
            AND pixel_room_activity IS NULL
            AND pixel_room_furniture_id IS NULL
        )
        OR
        (
            pixel_room_x_per_mille BETWEEN 70 AND 930
            AND pixel_room_y_per_mille BETWEEN 480 AND 840
            AND pixel_room_activity IN ('moving', 'status', 'furniture')
            AND (
                (pixel_room_activity = 'furniture'
                    AND pixel_room_furniture_id IN ('bookshelf', 'desk', 'sofa', 'tea_table'))
                OR
                (pixel_room_activity <> 'furniture' AND pixel_room_furniture_id IS NULL)
            )
        )
    );
"#;

const BEICHEN_CHAT_EXPORT_MIGRATION_SQL: &str = r#"
INSERT INTO yichen_server.workspace_content_exports (
    workspace_id, content_id, enabled, updated_at_unix_ms
)
SELECT workspace_id, 'server.beichen_chat', true, created_at_unix_ms
FROM yichen_server.workspaces
ON CONFLICT (workspace_id, content_id) DO NOTHING;
"#;

const SERVER_CONVERSATION_ROLE_SNAPSHOT_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_server.conversation_messages
    ADD COLUMN author_role_kind text;
UPDATE yichen_server.conversation_messages AS message
SET author_role_kind = role.role_kind
FROM yichen_server.server_roles AS role
WHERE role.workspace_id = message.workspace_id
  AND role.role_id = message.author_role_id;
UPDATE yichen_server.conversation_messages
SET author_role_kind = 'custom'
WHERE author_role_kind IS NULL;
UPDATE yichen_server.remote_capability_replays AS replay
SET result_json = jsonb_set(
    replay.result_json::jsonb,
    '{message,author_role_kind}',
    to_jsonb(message.author_role_kind),
    true
)::text
FROM yichen_server.conversation_messages AS message
WHERE replay.result_json::jsonb #>> '{message,message_id}' = message.message_id
  AND replay.result_json::jsonb #> '{message,author_role_kind}' IS NULL;
ALTER TABLE yichen_server.conversation_messages
    ALTER COLUMN author_role_kind SET NOT NULL,
    ADD CONSTRAINT conversation_messages_author_role_kind_valid CHECK (
        author_role_kind IN ('core_administrator', 'administrator', 'member', 'custom')
    );
"#;

const SERVER_PIXEL_ROOM_MIGRATION_SQL: &str = r#"
CREATE TABLE yichen_server.pixel_room_documents (
    workspace_id character(32) PRIMARY KEY
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    schema_version smallint NOT NULL CHECK (schema_version = 1),
    revision bigint NOT NULL CHECK (revision > 0),
    document_json text NOT NULL CHECK (octet_length(document_json) BETWEEN 2 AND 57344),
    updated_by_member_id character(32) NOT NULL,
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    FOREIGN KEY (workspace_id, updated_by_member_id)
        REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE RESTRICT
);
CREATE TABLE yichen_server.pixel_room_furniture_instances (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.pixel_room_documents(workspace_id) ON DELETE CASCADE,
    instance_id text NOT NULL CHECK (
        char_length(instance_id) BETWEEN 1 AND 128
        AND instance_id ~ '^[A-Za-z0-9._:-]+$'
    ),
    template_id text NOT NULL CHECK (char_length(template_id) BETWEEN 1 AND 64),
    document_revision bigint NOT NULL CHECK (document_revision > 0),
    column_index smallint NOT NULL CHECK (column_index BETWEEN 0 AND 19),
    row_index smallint NOT NULL CHECK (row_index BETWEEN 0 AND 13),
    rotation smallint NOT NULL CHECK (rotation IN (0, 90, 180, 270)),
    PRIMARY KEY (workspace_id, instance_id)
);
CREATE INDEX pixel_room_instances_template_idx
    ON yichen_server.pixel_room_furniture_instances(workspace_id, template_id);

CREATE TABLE yichen_server.pixel_room_assets (
    asset_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    owner_member_id character(32) NOT NULL,
    purpose text NOT NULL CHECK (purpose IN ('content', 'material')),
    asset_kind text NOT NULL CHECK (asset_kind IN ('image', 'audio', 'video')),
    mime_type text NOT NULL CHECK (mime_type IN (
        'image/png', 'image/jpeg', 'image/webp', 'image/gif',
        'audio/mpeg', 'audio/ogg', 'audio/wav', 'audio/mp4',
        'video/mp4', 'video/webm', 'video/quicktime'
    )),
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    byte_length bigint NOT NULL CHECK (byte_length BETWEEN 1 AND 536870912),
    sha256 character(64) NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    storage_key text NOT NULL CHECK (char_length(storage_key) BETWEEN 1 AND 256),
    state text NOT NULL CHECK (state IN ('pending', 'ready', 'removed')),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    UNIQUE (workspace_id, asset_id),
    FOREIGN KEY (workspace_id, owner_member_id)
        REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE CASCADE
);
CREATE INDEX pixel_room_assets_owner_idx
    ON yichen_server.pixel_room_assets(workspace_id, owner_member_id, state);
CREATE TABLE yichen_server.pixel_room_asset_uploads (
    upload_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    owner_member_id character(32) NOT NULL,
    asset_id character(32) NOT NULL,
    expected_byte_length bigint NOT NULL CHECK (expected_byte_length BETWEEN 1 AND 536870912),
    received_byte_length bigint NOT NULL DEFAULT 0 CHECK (
        received_byte_length >= 0 AND received_byte_length <= expected_byte_length
    ),
    expected_sha256 character(64) NOT NULL CHECK (expected_sha256 ~ '^[0-9a-f]{64}$'),
    state text NOT NULL CHECK (state IN ('open', 'committed', 'aborted', 'expired')),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms > created_at_unix_ms),
    UNIQUE (workspace_id, upload_id),
    FOREIGN KEY (workspace_id, owner_member_id)
        REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, asset_id)
        REFERENCES yichen_server.pixel_room_assets(workspace_id, asset_id) ON DELETE CASCADE
);
CREATE INDEX pixel_room_uploads_expiry_idx
    ON yichen_server.pixel_room_asset_uploads(state, expires_at_unix_ms);
-- Staging only. No ordinary remote capability action is allowed to append these
-- chunks; the dedicated resource transport will own this table.
CREATE TABLE yichen_server.pixel_room_asset_upload_chunks (
    workspace_id character(32) NOT NULL,
    upload_id character(32) NOT NULL,
    chunk_index integer NOT NULL CHECK (chunk_index >= 0),
    byte_offset bigint NOT NULL CHECK (byte_offset >= 0),
    chunk_bytes bytea NOT NULL CHECK (octet_length(chunk_bytes) BETWEEN 1 AND 98304),
    chunk_sha256 character(64) NOT NULL CHECK (chunk_sha256 ~ '^[0-9a-f]{64}$'),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    PRIMARY KEY (upload_id, chunk_index),
    UNIQUE (upload_id, byte_offset),
    FOREIGN KEY (workspace_id, upload_id)
        REFERENCES yichen_server.pixel_room_asset_uploads(workspace_id, upload_id)
        ON DELETE CASCADE
);

CREATE TABLE yichen_server.pixel_room_furniture_contents (
    content_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    furniture_instance_id text NOT NULL,
    owner_member_id character(32) NOT NULL,
    slot_key text NOT NULL CHECK (slot_key = 'primary'),
    content_kind text NOT NULL CHECK (content_kind IN ('text', 'web', 'image', 'audio', 'video')),
    payload_json text NOT NULL CHECK (octet_length(payload_json) BETWEEN 2 AND 17408),
    state text NOT NULL CHECK (state IN ('visible', 'removed')),
    revision bigint NOT NULL CHECK (revision > 0),
    owner_display_name text NOT NULL CHECK (char_length(owner_display_name) BETWEEN 1 AND 128),
    owner_role_id text NOT NULL CHECK (owner_role_id ~ '^[a-z0-9_]{1,64}$'),
    owner_role_kind text NOT NULL CHECK (
        owner_role_kind IN ('core_administrator', 'administrator', 'member', 'custom')
    ),
    moderation_reason text CHECK (moderation_reason IS NULL OR char_length(moderation_reason) <= 256),
    moderated_by_member_id character(32),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    UNIQUE (workspace_id, content_id),
    UNIQUE (workspace_id, furniture_instance_id, owner_member_id, slot_key),
    FOREIGN KEY (workspace_id, furniture_instance_id)
        REFERENCES yichen_server.pixel_room_furniture_instances(workspace_id, instance_id)
        ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, owner_member_id)
        REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, moderated_by_member_id)
        REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE SET NULL
);
CREATE INDEX pixel_room_contents_visible_idx
    ON yichen_server.pixel_room_furniture_contents(workspace_id, content_id)
    WHERE state = 'visible';
CREATE TABLE yichen_server.pixel_room_content_read_receipts (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    content_id character(32) NOT NULL,
    viewer_member_id character(32) NOT NULL,
    read_revision bigint NOT NULL CHECK (read_revision > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    PRIMARY KEY (content_id, viewer_member_id),
    FOREIGN KEY (workspace_id, content_id)
        REFERENCES yichen_server.pixel_room_furniture_contents(workspace_id, content_id)
        ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, viewer_member_id)
        REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE CASCADE
);

CREATE TABLE yichen_server.pixel_room_member_presence (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    member_id character(32) NOT NULL,
    column_index smallint NOT NULL CHECK (column_index BETWEEN 0 AND 19),
    row_index smallint NOT NULL CHECK (row_index BETWEEN 0 AND 13),
    activity text NOT NULL CHECK (activity IN ('idle', 'moving', 'status', 'furniture')),
    furniture_instance_id text,
    status_text text NOT NULL CHECK (char_length(status_text) <= 80),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms > updated_at_unix_ms),
    PRIMARY KEY (workspace_id, member_id),
    FOREIGN KEY (workspace_id, member_id)
        REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, furniture_instance_id)
        REFERENCES yichen_server.pixel_room_furniture_instances(workspace_id, instance_id)
        ON DELETE CASCADE,
    CHECK ((activity = 'furniture') = (furniture_instance_id IS NOT NULL))
);
CREATE INDEX pixel_room_presence_expiry_idx
    ON yichen_server.pixel_room_member_presence(workspace_id, expires_at_unix_ms);
CREATE TABLE yichen_server.pixel_room_system_presence (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    actor_id text NOT NULL CHECK (actor_id ~ '^[a-z0-9._:-]{1,128}$'),
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    column_index smallint NOT NULL CHECK (column_index BETWEEN 0 AND 19),
    row_index smallint NOT NULL CHECK (row_index BETWEEN 0 AND 13),
    activity text NOT NULL CHECK (activity IN ('idle', 'moving', 'status', 'furniture')),
    furniture_instance_id text,
    status_text text NOT NULL CHECK (char_length(status_text) <= 80),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, furniture_instance_id)
        REFERENCES yichen_server.pixel_room_furniture_instances(workspace_id, instance_id)
        ON DELETE CASCADE,
    CHECK ((activity = 'furniture') = (furniture_instance_id IS NOT NULL))
);
CREATE TABLE yichen_server.pixel_room_workspace_sequences (
    workspace_id character(32) PRIMARY KEY
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    last_sequence bigint NOT NULL DEFAULT 0 CHECK (last_sequence >= 0)
);

INSERT INTO yichen_server.pixel_room_documents (
    workspace_id, schema_version, revision, document_json,
    updated_by_member_id, updated_at_unix_ms
)
SELECT w.workspace_id, 1, 1,
       jsonb_build_object(
           'schema_version', 1, 'name', 'Pixel room', 'style_pack_id', 'common',
           'columns', 20, 'rows', 14,
           'tiles', (
               SELECT jsonb_agg(jsonb_build_object(
                   'tile_id', 'common.wood_floor', 'passable_override', NULL
               ) ORDER BY cell)
               FROM generate_series(1, 280) AS cell
           ),
           'furniture', jsonb_build_array(
               jsonb_build_object('instance_id', 'room-bookshelf', 'template_id', 'common.bookshelf',
                   'position', jsonb_build_object('column', 3, 'row', 3), 'rotation', 0,
                   'passable_override', NULL, 'actions', jsonb_build_array()),
               jsonb_build_object('instance_id', 'room-writing-desk', 'template_id', 'common.writing_desk',
                   'position', jsonb_build_object('column', 7, 'row', 3), 'rotation', 0,
                   'passable_override', NULL, 'actions', jsonb_build_array()),
               jsonb_build_object('instance_id', 'room-sofa', 'template_id', 'common.sofa',
                   'position', jsonb_build_object('column', 13, 'row', 6), 'rotation', 0,
                   'passable_override', NULL, 'actions', jsonb_build_array()),
               jsonb_build_object('instance_id', 'room-tea-table', 'template_id', 'common.tea_table',
                   'position', jsonb_build_object('column', 9, 'row', 7), 'rotation', 0,
                   'passable_override', NULL, 'actions', jsonb_build_array())
           )
       )::text,
       w.workspace_id, w.created_at_unix_ms
FROM yichen_server.workspaces w;
INSERT INTO yichen_server.pixel_room_furniture_instances (
    workspace_id, instance_id, template_id, document_revision,
    column_index, row_index, rotation
)
SELECT workspace_id, instance_id, template_id, 1, column_index, row_index, 0
FROM yichen_server.workspaces
CROSS JOIN (VALUES
    ('room-bookshelf', 'common.bookshelf', 3, 3),
    ('room-writing-desk', 'common.writing_desk', 7, 3),
    ('room-sofa', 'common.sofa', 13, 6),
    ('room-tea-table', 'common.tea_table', 9, 7)
) AS defaults(instance_id, template_id, column_index, row_index);
INSERT INTO yichen_server.pixel_room_workspace_sequences (workspace_id, last_sequence)
SELECT workspace_id, 1 FROM yichen_server.workspaces;
INSERT INTO yichen_server.pixel_room_system_presence (
    workspace_id, actor_id, display_name, column_index, row_index,
    activity, furniture_instance_id, status_text, updated_at_unix_ms
)
SELECT workspace_id, 'beichen', 'Beichen', 10, 5, 'status', NULL,
       'Available', created_at_unix_ms
FROM yichen_server.workspaces;
INSERT INTO yichen_server.workspace_content_exports (
    workspace_id, content_id, enabled, updated_at_unix_ms, allowed_role_ids_json
)
SELECT w.workspace_id, 'server.pixel_room', true, w.created_at_unix_ms,
       COALESCE((
           SELECT jsonb_agg(role.role_id ORDER BY role.role_id)::text
           FROM yichen_server.server_roles role
           WHERE role.workspace_id = w.workspace_id
       ), '["administrator","core_administrator","member"]')
FROM yichen_server.workspaces w
ON CONFLICT (workspace_id, content_id) DO NOTHING;
"#;

// Migration 15 attributes the initial room document to `workspace_id`. Servers
// created on schema 1..3 have a real workspace and owner record but no member
// projection, so its immutable foreign key would otherwise reject that upgrade.
// This preparation runs in the same transaction as migration 15. It also retires
// any older member projection for the owner identity instead of granting an old
// bearer card newly elevated owner authority.
const OWNER_PRINCIPAL_BEFORE_PIXEL_ROOM_SQL: &str = r#"
DO $yichen_owner_principal$
BEGIN
    IF EXISTS (
        SELECT 1
        FROM yichen_server.workspaces w
        JOIN yichen_server.owners o ON o.workspace_id = w.workspace_id
        JOIN yichen_server.members m ON m.member_id = w.workspace_id
        WHERE m.workspace_id <> w.workspace_id
           OR m.server_id <> w.server_id
           OR m.person_id <> o.person_id
    ) THEN
        RAISE EXCEPTION 'workspace member id is already bound to another principal';
    END IF;
END
$yichen_owner_principal$;

WITH repair_workspace AS (
    SELECT w.workspace_id, o.bound_at_unix_ms
    FROM yichen_server.workspaces w
    JOIN yichen_server.owners o ON o.workspace_id = w.workspace_id
    JOIN yichen_server.policy_state p ON p.workspace_id = w.workspace_id
    WHERE EXISTS (
        SELECT 1 FROM yichen_server.members existing
        WHERE existing.workspace_id = w.workspace_id
          AND existing.person_id = o.person_id
    )
      AND NOT (
        EXISTS (
            SELECT 1 FROM yichen_server.members principal
            WHERE principal.workspace_id = w.workspace_id
              AND principal.member_id = w.workspace_id
              AND principal.person_id = o.person_id
              AND principal.role = 'owner'
              AND principal.status = 'active'
              AND principal.primary_role_id = 'core_administrator'
              AND principal.policy_generation = p.policy_generation
        )
        AND EXISTS (
            SELECT 1 FROM yichen_server.member_devices device
            WHERE device.workspace_id = w.workspace_id
              AND device.member_id = w.workspace_id
              AND device.device_id = o.device_id
              AND device.device_public_key = o.device_public_key
              AND device.status = 'allowed'
        )
        AND NOT EXISTS (
            SELECT 1 FROM yichen_server.members duplicate
            WHERE duplicate.workspace_id = w.workspace_id
              AND duplicate.person_id = o.person_id
              AND duplicate.member_id <> w.workspace_id
              AND duplicate.status = 'active'
        )
        AND NOT EXISTS (
            SELECT 1 FROM yichen_server.member_devices extra_device
            WHERE extra_device.workspace_id = w.workspace_id
              AND extra_device.member_id = w.workspace_id
              AND extra_device.status = 'allowed'
              AND extra_device.device_id <> o.device_id
        )
      )
), advanced AS (
    UPDATE yichen_server.policy_state policy
    SET policy_generation = policy.policy_generation + 1,
        updated_at_unix_ms = GREATEST(
            policy.updated_at_unix_ms,
            repair_workspace.bound_at_unix_ms
        )
    FROM repair_workspace
    WHERE policy.workspace_id = repair_workspace.workspace_id
      AND policy.policy_generation < 9223372036854775807
    RETURNING policy.workspace_id, policy.policy_generation,
              policy.updated_at_unix_ms
), synchronized AS (
    UPDATE yichen_server.members member
    SET policy_generation = advanced.policy_generation,
        updated_at_unix_ms = GREATEST(
            member.updated_at_unix_ms,
            advanced.updated_at_unix_ms
        )
    FROM advanced
    WHERE member.workspace_id = advanced.workspace_id
    RETURNING member.workspace_id
), revoked AS (
    UPDATE yichen_server.short_sessions session
    SET state = 'revoked'
    FROM advanced
    WHERE session.workspace_id = advanced.workspace_id
      AND session.state = 'active'
    RETURNING session.workspace_id
)
SELECT count(*) FROM advanced;

UPDATE yichen_server.member_devices device
SET status = 'revoked', revoked_at_unix_ms = GREATEST(
        device.added_at_unix_ms,
        owner.bound_at_unix_ms
    )
FROM yichen_server.owners owner
JOIN yichen_server.members member
  ON member.workspace_id = owner.workspace_id
 AND member.person_id = owner.person_id
WHERE device.workspace_id = owner.workspace_id
  AND device.member_id = member.member_id
  AND device.status = 'allowed'
  AND NOT (
      device.member_id = owner.workspace_id
      AND device.device_id = owner.device_id
      AND device.device_public_key = owner.device_public_key
  );

UPDATE yichen_server.members legacy
SET status = 'removed',
    updated_at_unix_ms = GREATEST(legacy.updated_at_unix_ms, owner.bound_at_unix_ms)
FROM yichen_server.owners owner
WHERE legacy.workspace_id = owner.workspace_id
  AND legacy.person_id = owner.person_id
  AND legacy.member_id <> owner.workspace_id
  AND legacy.status <> 'removed';

INSERT INTO yichen_server.members (
    member_id, workspace_id, server_id, person_id, display_name, role, status,
    group_ids_json, policy_generation, created_at_unix_ms, updated_at_unix_ms,
    primary_role_id
)
SELECT w.workspace_id, w.workspace_id, w.server_id, o.person_id,
       COALESCE((
           SELECT legacy.display_name
           FROM yichen_server.members legacy
           WHERE legacy.workspace_id = w.workspace_id
             AND legacy.person_id = o.person_id
           ORDER BY legacy.created_at_unix_ms, legacy.member_id
           LIMIT 1
       ), 'Server owner'),
       'owner', 'active', '["all_members","core_administrator"]',
       p.policy_generation, LEAST(w.created_at_unix_ms, o.bound_at_unix_ms),
       GREATEST(w.created_at_unix_ms, o.bound_at_unix_ms), 'core_administrator'
FROM yichen_server.workspaces w
JOIN yichen_server.owners o ON o.workspace_id = w.workspace_id
JOIN yichen_server.policy_state p ON p.workspace_id = w.workspace_id
ON CONFLICT (member_id) DO UPDATE SET
    display_name = EXCLUDED.display_name,
    role = 'owner',
    status = 'active',
    group_ids_json = EXCLUDED.group_ids_json,
    policy_generation = EXCLUDED.policy_generation,
    updated_at_unix_ms = GREATEST(
        yichen_server.members.updated_at_unix_ms,
        EXCLUDED.updated_at_unix_ms
    ),
    primary_role_id = 'core_administrator'
WHERE yichen_server.members.workspace_id = EXCLUDED.workspace_id
  AND yichen_server.members.server_id = EXCLUDED.server_id
  AND yichen_server.members.person_id = EXCLUDED.person_id;

INSERT INTO yichen_server.member_devices (
    workspace_id, member_id, device_id, device_public_key, device_name,
    device_type, status, added_at_unix_ms, revoked_at_unix_ms
)
SELECT o.workspace_id, o.workspace_id, o.device_id, o.device_public_key,
       'Server owner device', 'desktop', 'allowed', o.bound_at_unix_ms, NULL
FROM yichen_server.owners o
ON CONFLICT (member_id, device_id) DO UPDATE SET
    device_public_key = EXCLUDED.device_public_key,
    status = 'allowed',
    revoked_at_unix_ms = NULL
WHERE yichen_server.member_devices.workspace_id = EXCLUDED.workspace_id;

DELETE FROM yichen_server.member_group_memberships membership
USING yichen_server.owners owner
WHERE membership.workspace_id = owner.workspace_id
  AND membership.member_id = owner.workspace_id
  AND membership.group_id NOT IN ('all_members', 'core_administrator');

INSERT INTO yichen_server.member_group_memberships (
    workspace_id, member_id, group_id
)
SELECT owner.workspace_id, owner.workspace_id, required.group_id
FROM yichen_server.owners owner
CROSS JOIN (VALUES ('all_members'), ('core_administrator')) AS required(group_id)
ON CONFLICT (workspace_id, member_id, group_id) DO NOTHING;

DO $yichen_owner_principal_validation$
BEGIN
    IF EXISTS (
        SELECT 1
        FROM yichen_server.workspaces w
        JOIN yichen_server.owners o ON o.workspace_id = w.workspace_id
        JOIN yichen_server.policy_state p ON p.workspace_id = w.workspace_id
        WHERE NOT EXISTS (
            SELECT 1 FROM yichen_server.members member
            WHERE member.workspace_id = w.workspace_id
              AND member.member_id = w.workspace_id
              AND member.server_id = w.server_id
              AND member.person_id = o.person_id
              AND member.role = 'owner'
              AND member.status = 'active'
              AND member.primary_role_id = 'core_administrator'
              AND member.policy_generation = p.policy_generation
        )
        OR NOT EXISTS (
            SELECT 1 FROM yichen_server.member_devices device
            WHERE device.workspace_id = w.workspace_id
              AND device.member_id = w.workspace_id
              AND device.device_id = o.device_id
              AND device.device_public_key = o.device_public_key
              AND device.status = 'allowed'
        )
        OR EXISTS (
            SELECT 1 FROM yichen_server.members duplicate
            WHERE duplicate.workspace_id = w.workspace_id
              AND duplicate.person_id = o.person_id
              AND duplicate.member_id <> w.workspace_id
              AND duplicate.status = 'active'
        )
    ) THEN
        RAISE EXCEPTION 'server owner principal preparation did not converge';
    END IF;
END
$yichen_owner_principal_validation$;
"#;

const SERVER_PIXEL_ROOM_RESOURCE_SCOPE_MIGRATION_SQL: &str = r#"
-- Migration 15 originally reused the capability replay table but its operation
-- constraint admitted only the generic capability wire scope. Resource writes
-- use a separate envelope and must retain idempotency without weakening that
-- distinction.
ALTER TABLE yichen_server.remote_capability_replays
    DROP CONSTRAINT IF EXISTS remote_capability_replays_operation_check;
ALTER TABLE yichen_server.remote_capability_replays
    ADD CONSTRAINT remote_capability_replays_operation_check CHECK (
        operation IN ('workspace.capability.invoke', 'workspace.resource.invoke')
    );
CREATE INDEX IF NOT EXISTS remote_capability_replays_member_scope_expiry_idx
    ON yichen_server.remote_capability_replays(
        workspace_id, member_id, operation, expires_at_unix_ms
    );

-- The updater is an authenticated audit snapshot, not ownership. Keeping a
-- foreign key here prevented the existing owner-principal repair migration from
-- replacing a stale member projection while preserving the room document.
ALTER TABLE yichen_server.pixel_room_documents
    DROP CONSTRAINT IF EXISTS pixel_room_documents_workspace_id_updated_by_member_id_fkey;

-- Align databases that already applied migration 15 with the resource contract.
ALTER TABLE yichen_server.pixel_room_assets
    DROP CONSTRAINT IF EXISTS pixel_room_assets_byte_length_check;
ALTER TABLE yichen_server.pixel_room_assets
    ADD CONSTRAINT pixel_room_assets_byte_length_check
    CHECK (byte_length BETWEEN 1 AND 33554432) NOT VALID;
ALTER TABLE yichen_server.pixel_room_asset_uploads
    DROP CONSTRAINT IF EXISTS pixel_room_asset_uploads_expected_byte_length_check;
ALTER TABLE yichen_server.pixel_room_asset_uploads
    ADD CONSTRAINT pixel_room_asset_uploads_expected_byte_length_check
    CHECK (expected_byte_length BETWEEN 1 AND 33554432) NOT VALID;
ALTER TABLE yichen_server.pixel_room_asset_upload_chunks
    DROP CONSTRAINT IF EXISTS pixel_room_asset_upload_chunks_chunk_bytes_check;
ALTER TABLE yichen_server.pixel_room_asset_upload_chunks
    ADD CONSTRAINT pixel_room_asset_upload_chunks_chunk_bytes_check
    CHECK (octet_length(chunk_bytes) BETWEEN 1 AND 46080) NOT VALID;
"#;

const SERVER_PIXEL_ROOM_PRESENCE_WATERMARK_MIGRATION_SQL: &str = r#"
-- A cleared presence is retained as an invisible timestamp watermark. This
-- prevents an older request from another device from recreating stale state.
ALTER TABLE yichen_server.pixel_room_member_presence
    DROP CONSTRAINT IF EXISTS pixel_room_member_presence_expires_at_unix_ms_check;
ALTER TABLE yichen_server.pixel_room_member_presence
    DROP CONSTRAINT IF EXISTS pixel_room_member_presence_check;
ALTER TABLE yichen_server.pixel_room_member_presence
    ADD CONSTRAINT pixel_room_member_presence_expiry_v2_check
    CHECK (expires_at_unix_ms >= updated_at_unix_ms);
"#;

const SERVER_MEMBER_PROFILE_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_server.members
    ADD COLUMN admin_note text NOT NULL DEFAULT '' CHECK (char_length(admin_note) <= 2000);
CREATE TABLE yichen_server.member_profile_answers (
    member_id character(32) NOT NULL
        REFERENCES yichen_server.members(member_id) ON DELETE CASCADE,
    field_id text NOT NULL CHECK (field_id ~ '^[a-z0-9_]{1,64}$'),
    answer_text text NOT NULL CHECK (char_length(answer_text) <= 2000),
    PRIMARY KEY (member_id, field_id)
);
-- Copy registration evidence once; administrative edits never rewrite signed applications.
INSERT INTO yichen_server.member_profile_answers (member_id, field_id, answer_text)
SELECT DISTINCT ON (m.member_id, answer.field_id)
    m.member_id, answer.field_id, answer.answer_text
FROM yichen_server.members m
JOIN yichen_server.registration_applications a
  ON a.workspace_id = m.workspace_id AND a.person_id = m.person_id AND a.status = 'approved'
JOIN yichen_server.registration_application_answers answer ON answer.application_id = a.application_id
ORDER BY m.member_id, answer.field_id, a.submitted_at_unix_ms, a.application_id;
"#;

const FRAMEWORK_CONNECTOR_MIGRATION_SQL: &str = r#"
-- The former UI-only export must not silently grant access after upgrading.
UPDATE yichen_server.workspace_content_exports SET enabled = false
WHERE content_id = 'server.beichen_chat';
-- Conversation identities are not membership identities. Human actors retain
-- their existing IDs; only authenticated members may use client-side commands.
CREATE TABLE yichen_server.conversation_actors (
    workspace_id character(32) NOT NULL REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    actor_id character(32) NOT NULL,
    member_id character(32),
    PRIMARY KEY (workspace_id, actor_id),
    UNIQUE (workspace_id, member_id),
    CHECK (member_id IS NULL OR member_id = actor_id),
    FOREIGN KEY (workspace_id, member_id) REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE CASCADE
);
INSERT INTO yichen_server.conversation_actors (workspace_id, actor_id, member_id)
SELECT workspace_id, member_id, member_id FROM yichen_server.members;
CREATE FUNCTION yichen_server.project_member_conversation_actor() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO yichen_server.conversation_actors (workspace_id, actor_id, member_id)
    VALUES (NEW.workspace_id, NEW.member_id, NEW.member_id);
    RETURN NEW;
END;
$$;
CREATE TRIGGER project_member_conversation_actor AFTER INSERT ON yichen_server.members
FOR EACH ROW EXECUTE FUNCTION yichen_server.project_member_conversation_actor();
ALTER TABLE yichen_server.conversation_threads
    DROP CONSTRAINT conversation_threads_workspace_id_direct_member_low_id_fkey,
    DROP CONSTRAINT conversation_threads_workspace_id_direct_member_high_id_fkey,
    ADD FOREIGN KEY (workspace_id, direct_member_low_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE RESTRICT,
    ADD FOREIGN KEY (workspace_id, direct_member_high_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE RESTRICT;
ALTER TABLE yichen_server.conversation_messages
    DROP CONSTRAINT conversation_messages_workspace_id_author_member_id_fkey,
    ADD FOREIGN KEY (workspace_id, author_member_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE RESTRICT;
CREATE TABLE yichen_server.framework_connector (
    workspace_id character(32) PRIMARY KEY
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    actor_id character(32) UNIQUE,
    display_name text CHECK (char_length(display_name) BETWEEN 1 AND 128),
    avatar_data_url text,
    profile_revision bigint NOT NULL DEFAULT 1 CHECK (profile_revision > 0),
    inbound_workspace_event_sequence bigint NOT NULL DEFAULT 0
        CHECK (inbound_workspace_event_sequence >= 0),
    FOREIGN KEY (workspace_id, actor_id) REFERENCES yichen_server.conversation_actors(workspace_id, actor_id)
);
CREATE VIEW yichen_server.conversation_actor_profiles AS
SELECT m.workspace_id, m.member_id AS actor_id, m.display_name,
       m.primary_role_id AS role_id, r.display_name AS role_label, m.status = 'active' AS enabled
FROM yichen_server.members m JOIN yichen_server.server_roles r
ON r.workspace_id = m.workspace_id AND r.role_id = m.primary_role_id
UNION ALL
SELECT f.workspace_id, f.actor_id, f.display_name, 'framework', 'Beichen', e.enabled
FROM yichen_server.framework_connector f JOIN yichen_server.workspace_content_exports e
ON e.workspace_id = f.workspace_id AND e.content_id = 'server.beichen_chat'
WHERE f.actor_id IS NOT NULL;
CREATE TABLE yichen_server.framework_reply_receipts (
    workspace_id character(32) NOT NULL
        REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    response_id text NOT NULL CHECK (char_length(response_id) BETWEEN 1 AND 256),
    message_id character(32) NOT NULL REFERENCES yichen_server.conversation_messages(message_id),
    PRIMARY KEY (workspace_id, response_id)
);
"#;

const SERVER_PIXEL_ROOM_WORLD_MIGRATION_SQL: &str = r#"
CREATE TABLE yichen_server.pixel_room_world_documents (
    workspace_id character(32) NOT NULL REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    scope_key text NOT NULL CHECK (scope_key = 'published' OR scope_key ~ '^draft:[a-f0-9]{32}$'),
    revision bigint NOT NULL CHECK (revision >= 0),
    world_json text NOT NULL CHECK (octet_length(world_json) BETWEEN 2 AND 2097152),
    updated_by_member_id character(32) NOT NULL,
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, scope_key),
    FOREIGN KEY (workspace_id, updated_by_member_id) REFERENCES yichen_server.members(workspace_id, member_id)
);
CREATE TABLE yichen_server.pixel_room_world_asset_refs (
    workspace_id character(32) NOT NULL,
    scope_key text NOT NULL,
    asset_id character(32) NOT NULL,
    PRIMARY KEY (workspace_id, scope_key, asset_id),
    FOREIGN KEY (workspace_id, scope_key) REFERENCES yichen_server.pixel_room_world_documents(workspace_id, scope_key) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, asset_id) REFERENCES yichen_server.pixel_room_assets(workspace_id, asset_id)
);
CREATE TABLE yichen_server.pixel_room_world_uploads (
    workspace_id character(32) NOT NULL REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    owner_member_id character(32) NOT NULL,
    upload_id character(32) NOT NULL,
    mode text NOT NULL CHECK (mode IN ('draft', 'publish', 'shared')),
    expected_revision bigint NOT NULL CHECK (expected_revision >= 0),
    part_count integer NOT NULL CHECK (part_count BETWEEN 1 AND 128),
    received_parts integer NOT NULL DEFAULT 0 CHECK (received_parts BETWEEN 0 AND 128),
    total_byte_length integer NOT NULL CHECK (total_byte_length BETWEEN 1 AND 2097152),
    received_byte_length integer NOT NULL DEFAULT 0 CHECK (received_byte_length BETWEEN 0 AND 2097152),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, upload_id),
    FOREIGN KEY (workspace_id, owner_member_id) REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE CASCADE
);
CREATE TABLE yichen_server.pixel_room_world_upload_parts (
    workspace_id character(32) NOT NULL,
    upload_id character(32) NOT NULL,
    part_index integer NOT NULL CHECK (part_index BETWEEN 0 AND 127),
    fragment text NOT NULL CHECK (octet_length(fragment) BETWEEN 1 AND 32768),
    PRIMARY KEY (workspace_id, upload_id, part_index),
    FOREIGN KEY (workspace_id, upload_id) REFERENCES yichen_server.pixel_room_world_uploads(workspace_id, upload_id) ON DELETE CASCADE
);
CREATE TABLE yichen_server.pixel_room_world_presence (
    workspace_id character(32) NOT NULL REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    member_id character(32) NOT NULL,
    actor_kind text NOT NULL CHECK (actor_kind IN ('member', 'beichen')),
    view_id character(32) NOT NULL,
    map_id text NOT NULL,
    column_index smallint NOT NULL CHECK (column_index BETWEEN 0 AND 63),
    row_index smallint NOT NULL CHECK (row_index BETWEEN 0 AND 63),
    pose text NOT NULL CHECK (pose IN ('standing', 'walking', 'sitting', 'lying')),
    status_text text NOT NULL CHECK (char_length(status_text) <= 80),
    furniture_instance_id text,
    use_point_id text,
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms >= updated_at_unix_ms),
    PRIMARY KEY (workspace_id, member_id, actor_kind),
    FOREIGN KEY (workspace_id, member_id) REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE CASCADE,
    CHECK ((furniture_instance_id IS NULL) = (use_point_id IS NULL)),
    CHECK (expires_at_unix_ms <= updated_at_unix_ms + 600000)
);
CREATE INDEX pixel_room_world_presence_expiry_idx ON yichen_server.pixel_room_world_presence(workspace_id, expires_at_unix_ms);
"#;

const SERVER_ACCOUNT_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_server.members ADD COLUMN account_managed boolean NOT NULL DEFAULT false;
DROP INDEX yichen_server.members_active_person_unique;
CREATE UNIQUE INDEX members_active_legacy_person_unique ON yichen_server.members(workspace_id, person_id) WHERE status = 'active' AND NOT account_managed;
CREATE TABLE yichen_server.accounts (
    account_id character(32) PRIMARY KEY,
    workspace_id character(32) NOT NULL REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    account_name text NOT NULL CHECK (account_name ~ '^[a-z0-9_.-]{3,64}$'),
    application_id character(32) NOT NULL UNIQUE REFERENCES yichen_server.registration_applications(application_id) ON DELETE CASCADE,
    member_id character(32) UNIQUE REFERENCES yichen_server.members(member_id) ON DELETE CASCADE,
    salt_hex character(32) NOT NULL,
    verifier_hex character(64) NOT NULL,
    credential_generation bigint NOT NULL CHECK (credential_generation > 0),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    UNIQUE (workspace_id, account_name),
    CHECK (member_id IS NULL OR member_id = account_id)
);
CREATE TABLE yichen_server.account_grants (
    grant_id character(32) PRIMARY KEY,
    account_id character(32) NOT NULL REFERENCES yichen_server.accounts(account_id) ON DELETE CASCADE,
    person_id character(64) NOT NULL,
    device_id character(32) NOT NULL,
    device_public_key character(64) NOT NULL,
    secret_hash_hex character(64) NOT NULL,
    credential_generation bigint NOT NULL CHECK (credential_generation > 0),
    revoked boolean NOT NULL DEFAULT false,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms > created_at_unix_ms)
);
CREATE UNIQUE INDEX account_grants_active_actor_device ON yichen_server.account_grants(account_id, person_id, device_id) WHERE NOT revoked;
ALTER TABLE yichen_server.member_devices ADD COLUMN actor_person_id character(64);
UPDATE yichen_server.member_devices d SET actor_person_id = m.person_id FROM yichen_server.members m WHERE m.member_id = d.member_id;
ALTER TABLE yichen_server.member_devices ALTER COLUMN actor_person_id SET NOT NULL;
CREATE FUNCTION yichen_server.set_member_device_actor() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.actor_person_id IS NULL THEN
        SELECT person_id INTO NEW.actor_person_id FROM yichen_server.members WHERE member_id = NEW.member_id;
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER member_device_actor_default BEFORE INSERT ON yichen_server.member_devices
    FOR EACH ROW EXECUTE FUNCTION yichen_server.set_member_device_actor();
ALTER TABLE yichen_server.short_sessions ADD COLUMN account_authorization_json text;
"#;

const SERVER_PIXEL_ROOM_VIEW_LEASE_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_server.pixel_room_world_presence ADD COLUMN direction text CHECK (direction IS NULL OR direction IN ('down','left','up','right'));
ALTER TABLE yichen_server.pixel_room_world_presence ADD COLUMN character_action text CHECK (character_action IS NULL OR character_action IN ('idle','walk','sit','lie','work','work-seated','exercise'));
CREATE TABLE yichen_server.pixel_room_world_presence_views (
    workspace_id character(32) NOT NULL REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    member_id character(32) NOT NULL,
    actor_kind text NOT NULL CHECK (actor_kind IN ('member','beichen')),
    view_id character(32) NOT NULL,
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms >= updated_at_unix_ms AND expires_at_unix_ms <= updated_at_unix_ms + 600000),
    PRIMARY KEY (workspace_id,member_id,actor_kind,view_id),
    FOREIGN KEY (workspace_id,member_id) REFERENCES yichen_server.members(workspace_id,member_id) ON DELETE CASCADE
);
INSERT INTO yichen_server.pixel_room_world_presence_views (workspace_id,member_id,actor_kind,view_id,updated_at_unix_ms,expires_at_unix_ms)
    SELECT workspace_id,member_id,actor_kind,view_id,updated_at_unix_ms,expires_at_unix_ms FROM yichen_server.pixel_room_world_presence;
"#;

const SERVER_PIXEL_ROOM_FORMAL_FORMAT_MIGRATION_SQL: &str = r#"
-- Only pixel-room data is retired. Identity, exports, conversations and Beichen state remain intact.
DO $pixel_room_retirement$
BEGIN
    -- A room format fault must not block global server migrations or retire any room rows.
    BEGIN
        IF EXISTS (SELECT 1 FROM yichen_server.pixel_room_world_documents
                   WHERE NOT COALESCE(jsonb_typeof(world_json::jsonb->'schemaVersion') = 'number'
                                      AND world_json::jsonb->>'schemaVersion' IN ('1','2','3'), false)) THEN
            RETURN;
        END IF;
    EXCEPTION WHEN invalid_text_representation OR untranslatable_character OR numeric_value_out_of_range THEN
        RETURN;
    END;
    DELETE FROM yichen_server.pixel_room_world_documents
        WHERE world_json::jsonb->>'schemaVersion' IN ('1','2');
    DELETE FROM yichen_server.pixel_room_world_uploads;
    DELETE FROM yichen_server.pixel_room_world_presence_views presence
        WHERE NOT EXISTS (SELECT 1 FROM yichen_server.pixel_room_world_documents world
                          WHERE world.workspace_id=presence.workspace_id AND world.scope_key='published');
    DELETE FROM yichen_server.pixel_room_world_presence presence
        WHERE NOT EXISTS (SELECT 1 FROM yichen_server.pixel_room_world_documents world
                          WHERE world.workspace_id=presence.workspace_id AND world.scope_key='published');
    -- Clear only obsolete furniture attachment, preserving the trusted publisher's coarse status.
    UPDATE yichen_server.pixel_room_system_presence
        SET activity='status', furniture_instance_id=NULL WHERE furniture_instance_id IS NOT NULL;
    DELETE FROM yichen_server.pixel_room_documents;
    DELETE FROM yichen_server.pixel_room_member_presence;
    -- Asset bytes are in upload chunks; preserve the complete backing rows for every formal-world reference.
    DELETE FROM yichen_server.pixel_room_assets asset
        WHERE NOT EXISTS (SELECT 1 FROM yichen_server.pixel_room_world_asset_refs ref
                          WHERE ref.workspace_id=asset.workspace_id AND ref.asset_id=asset.asset_id);
END
$pixel_room_retirement$;
"#;

// Migration 24 is immutable. Transaction-local guards prevent its broad cleanup
// from cascading into still-used uploads, attachments and dynamic projections.
const SERVER_PIXEL_ROOM_RETIREMENT_GUARDS_SQL: &str = r#"
CREATE FUNCTION yichen_server.pixel_room_retirement_guard() RETURNS trigger
LANGUAGE plpgsql AS $guard$
BEGIN
    IF TG_OP = 'DELETE' THEN RETURN NULL; END IF;
    RETURN OLD;
END
$guard$;
CREATE TRIGGER pixel_room_retirement_guard BEFORE DELETE ON yichen_server.pixel_room_world_presence_views
FOR EACH ROW EXECUTE FUNCTION yichen_server.pixel_room_retirement_guard();
CREATE TRIGGER pixel_room_retirement_guard BEFORE DELETE ON yichen_server.pixel_room_world_presence
FOR EACH ROW EXECUTE FUNCTION yichen_server.pixel_room_retirement_guard();
CREATE TRIGGER pixel_room_retirement_guard BEFORE DELETE ON yichen_server.pixel_room_documents
FOR EACH ROW EXECUTE FUNCTION yichen_server.pixel_room_retirement_guard();
CREATE TRIGGER pixel_room_retirement_guard BEFORE DELETE ON yichen_server.pixel_room_member_presence
FOR EACH ROW EXECUTE FUNCTION yichen_server.pixel_room_retirement_guard();
CREATE TRIGGER pixel_room_retirement_guard BEFORE DELETE ON yichen_server.pixel_room_assets
FOR EACH ROW EXECUTE FUNCTION yichen_server.pixel_room_retirement_guard();
CREATE TRIGGER pixel_room_retirement_guard BEFORE UPDATE ON yichen_server.pixel_room_system_presence
FOR EACH ROW EXECUTE FUNCTION yichen_server.pixel_room_retirement_guard();
"#;

const SERVER_PIXEL_ROOM_RETIREMENT_GUARDS_COMPLETION_SQL: &str = r#"
DROP TRIGGER pixel_room_retirement_guard ON yichen_server.pixel_room_world_presence_views;
DROP TRIGGER pixel_room_retirement_guard ON yichen_server.pixel_room_world_presence;
DROP TRIGGER pixel_room_retirement_guard ON yichen_server.pixel_room_documents;
DROP TRIGGER pixel_room_retirement_guard ON yichen_server.pixel_room_member_presence;
DROP TRIGGER pixel_room_retirement_guard ON yichen_server.pixel_room_assets;
DROP TRIGGER pixel_room_retirement_guard ON yichen_server.pixel_room_system_presence;
DROP FUNCTION yichen_server.pixel_room_retirement_guard();
"#;

const SERVER_PIXEL_ROOM_RETIRED_WORLD_CLEANUP_SQL: &str = r#"
-- Owner SQLite publication is the sole room source. These obsolete PG layout
-- documents and staging parts are not asset bytes, chat or dynamic presence.
DELETE FROM yichen_server.pixel_room_world_documents;
DELETE FROM yichen_server.pixel_room_world_uploads;
"#;

const SERVER_CONVERSATION_GROUPS_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_server.conversation_threads
    DROP CONSTRAINT conversation_threads_thread_kind_check,
    DROP CONSTRAINT conversation_threads_check1,
    ADD CONSTRAINT conversation_threads_thread_kind_check
        CHECK (thread_kind IN ('public_room', 'direct', 'group')),
    ADD CONSTRAINT conversation_threads_participants_check CHECK (
        (thread_kind IN ('public_room', 'group')
            AND direct_member_low_id IS NULL AND direct_member_high_id IS NULL)
        OR (thread_kind = 'direct'
            AND direct_member_low_id IS NOT NULL AND direct_member_high_id IS NOT NULL
            AND direct_member_low_id < direct_member_high_id)
    );
CREATE TABLE yichen_server.conversation_groups (
    workspace_id character(32) NOT NULL,
    thread_id character(32) NOT NULL,
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    creator_member_id character(32) NOT NULL,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    dissolved_at_unix_ms bigint CHECK (dissolved_at_unix_ms >= created_at_unix_ms),
    PRIMARY KEY (workspace_id, thread_id),
    FOREIGN KEY (workspace_id, thread_id)
        REFERENCES yichen_server.conversation_threads(workspace_id, thread_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, creator_member_id)
        REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE RESTRICT
);
CREATE TABLE yichen_server.conversation_group_members (
    workspace_id character(32) NOT NULL,
    thread_id character(32) NOT NULL,
    actor_id character(32) NOT NULL,
    PRIMARY KEY (workspace_id, thread_id, actor_id),
    FOREIGN KEY (workspace_id, thread_id)
        REFERENCES yichen_server.conversation_groups(workspace_id, thread_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, actor_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE RESTRICT
);
CREATE INDEX conversation_group_member_threads_idx
    ON yichen_server.conversation_group_members(workspace_id, actor_id, thread_id);
"#;

const SERVER_CONVERSATION_GUEST_RELAY_MIGRATION_SQL: &str = r#"
CREATE TABLE yichen_server.conversation_guest_ai (
    workspace_id character(32) NOT NULL REFERENCES yichen_server.workspaces(workspace_id) ON DELETE CASCADE,
    owner_member_id character(32) NOT NULL,
    source_workspace_id character(32) NOT NULL CHECK (source_workspace_id ~ '^[a-f0-9]{32}$'),
    actor_id character(32) NOT NULL,
    registered_person_id character(64) NOT NULL,
    registered_device_id character(32) NOT NULL,
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    avatar_data_url text CHECK (avatar_data_url IS NULL OR octet_length(avatar_data_url) <= 32768),
    enabled boolean NOT NULL DEFAULT false,
    inbound_workspace_event_sequence bigint NOT NULL CHECK (inbound_workspace_event_sequence >= 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, owner_member_id),
    UNIQUE (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, owner_member_id) REFERENCES yichen_server.members(workspace_id, member_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, actor_id) REFERENCES yichen_server.conversation_actors(workspace_id, actor_id)
);
CREATE TABLE yichen_server.conversation_guest_ai_deliveries (
    workspace_id character(32) NOT NULL,
    actor_id character(32) NOT NULL,
    message_id character(32) NOT NULL REFERENCES yichen_server.conversation_messages(message_id),
    thread_id character(32) NOT NULL,
    workspace_event_sequence bigint NOT NULL CHECK (workspace_event_sequence > 0),
    PRIMARY KEY (workspace_id, actor_id, message_id),
    UNIQUE (workspace_id, actor_id, workspace_event_sequence),
    FOREIGN KEY (workspace_id, actor_id) REFERENCES yichen_server.conversation_guest_ai(workspace_id, actor_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, thread_id) REFERENCES yichen_server.conversation_threads(workspace_id, thread_id)
);
CREATE TABLE yichen_server.conversation_guest_ai_accepted_threads (
    workspace_id character(32) NOT NULL,
    actor_id character(32) NOT NULL,
    thread_id character(32) NOT NULL,
    accepted_workspace_event_sequence bigint NOT NULL CHECK (accepted_workspace_event_sequence > 0),
    PRIMARY KEY (workspace_id, actor_id, thread_id),
    FOREIGN KEY (workspace_id, actor_id) REFERENCES yichen_server.conversation_guest_ai(workspace_id, actor_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, thread_id) REFERENCES yichen_server.conversation_threads(workspace_id, thread_id)
);
CREATE TABLE yichen_server.conversation_guest_ai_reply_receipts (
    workspace_id character(32) NOT NULL,
    actor_id character(32) NOT NULL,
    publication_id text NOT NULL CHECK (char_length(publication_id) BETWEEN 1 AND 256),
    message_id character(32) NOT NULL REFERENCES yichen_server.conversation_messages(message_id),
    PRIMARY KEY (workspace_id, actor_id, publication_id),
    FOREIGN KEY (workspace_id, actor_id) REFERENCES yichen_server.conversation_guest_ai(workspace_id, actor_id) ON DELETE CASCADE
);
CREATE TABLE yichen_server.conversation_guest_ai_status (
    workspace_id character(32) NOT NULL,
    actor_id character(32) NOT NULL,
    phase text NOT NULL CHECK (phase IN ('idle','queued','thinking','tool','responding','waiting','qq')),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, actor_id) REFERENCES yichen_server.conversation_guest_ai(workspace_id, actor_id) ON DELETE CASCADE
);
CREATE OR REPLACE VIEW yichen_server.conversation_actor_profiles AS
SELECT m.workspace_id, m.member_id AS actor_id, m.display_name,
       m.primary_role_id AS role_id, r.display_name AS role_label, m.status = 'active' AS enabled
FROM yichen_server.members m JOIN yichen_server.server_roles r
ON r.workspace_id = m.workspace_id AND r.role_id = m.primary_role_id
UNION ALL
SELECT f.workspace_id, f.actor_id, f.display_name, 'framework', 'Beichen', e.enabled
FROM yichen_server.framework_connector f JOIN yichen_server.workspace_content_exports e
ON e.workspace_id = f.workspace_id AND e.content_id = 'server.beichen_chat'
WHERE f.actor_id IS NOT NULL
UNION ALL
SELECT g.workspace_id, g.actor_id, g.display_name, 'guest_framework', 'Guest Beichen',
       g.enabled AND m.status = 'active'
FROM yichen_server.conversation_guest_ai g
JOIN yichen_server.members m ON m.workspace_id = g.workspace_id AND m.member_id = g.owner_member_id;
"#;

const SERVER_AUTHORIZATION_MIGRATION_SQL: &str = r#"
CREATE TABLE yichen_server.authorization_state (
    workspace_id character(32) PRIMARY KEY REFERENCES yichen_server.workspaces(workspace_id),
    initialized_at_unix_ms bigint NOT NULL CHECK (initialized_at_unix_ms > 0),
    catalog_json text NOT NULL,
    active boolean NOT NULL DEFAULT false
);
CREATE TABLE yichen_server.authorization_groups (
    workspace_id character(32) NOT NULL REFERENCES yichen_server.authorization_state(workspace_id),
    group_id text NOT NULL CHECK (char_length(group_id) BETWEEN 1 AND 128),
    display_name text NOT NULL CHECK (char_length(display_name) BETWEEN 1 AND 128),
    revision bigint NOT NULL CHECK (revision > 0),
    template_revision bigint NOT NULL CHECK (template_revision > 0),
    template_json text NOT NULL,
    PRIMARY KEY (workspace_id, group_id)
);
CREATE TABLE yichen_server.authorization_snapshots (
    workspace_id character(32) NOT NULL,
    member_id character(32) NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    group_id text NOT NULL CHECK (group_id <> 'core_administrator'),
    snapshot_json text NOT NULL,
    origin_json text NOT NULL,
    PRIMARY KEY (workspace_id, member_id, revision),
    UNIQUE (workspace_id, member_id, revision, group_id),
    FOREIGN KEY (workspace_id, member_id) REFERENCES yichen_server.members(workspace_id, member_id)
);
CREATE TABLE yichen_server.authorization_group_tombstones (
    workspace_id character(32) NOT NULL REFERENCES yichen_server.authorization_state(workspace_id),
    group_id text NOT NULL,
    PRIMARY KEY (workspace_id, group_id)
);
CREATE TABLE yichen_server.authorization_current (
    workspace_id character(32) NOT NULL,
    member_id character(32) NOT NULL,
    group_id text NOT NULL CHECK (group_id <> 'core_administrator'),
    revision bigint NOT NULL CHECK (revision > 0),
    PRIMARY KEY (workspace_id, member_id),
    FOREIGN KEY (workspace_id, member_id, revision, group_id) REFERENCES yichen_server.authorization_snapshots(workspace_id, member_id, revision, group_id),
    FOREIGN KEY (workspace_id, group_id) REFERENCES yichen_server.authorization_groups(workspace_id, group_id) ON DELETE RESTRICT
);
CREATE TABLE yichen_server.authorization_operations (
    workspace_id character(32) NOT NULL REFERENCES yichen_server.authorization_state(workspace_id),
    operation_id text NOT NULL,
    actor_key text NOT NULL,
    request_fingerprint character(64) NOT NULL,
    receipt_json text NOT NULL,
    occurred_at_unix_ms bigint NOT NULL CHECK (occurred_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, operation_id)
);
CREATE TABLE yichen_server.authorization_audit (
    workspace_id character(32) NOT NULL,
    operation_id text NOT NULL,
    actor_key text NOT NULL,
    trace_id text NOT NULL,
    change_json text NOT NULL,
    occurred_at_unix_ms bigint NOT NULL CHECK (occurred_at_unix_ms > 0),
    PRIMARY KEY (workspace_id, operation_id),
    FOREIGN KEY (workspace_id, operation_id) REFERENCES yichen_server.authorization_operations(workspace_id, operation_id)
);
CREATE TABLE yichen_server.authorization_previews (
    workspace_id character(32) NOT NULL REFERENCES yichen_server.authorization_state(workspace_id),
    preview_id text NOT NULL,
    actor_key text NOT NULL,
    preview_json text NOT NULL,
    PRIMARY KEY (workspace_id, preview_id)
);
CREATE FUNCTION yichen_server.authorization_snapshot_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'authorization snapshot history is immutable';
END;
$$;
CREATE TRIGGER authorization_snapshot_immutable BEFORE UPDATE OR DELETE ON yichen_server.authorization_snapshots
    FOR EACH ROW EXECUTE FUNCTION yichen_server.authorization_snapshot_immutable();
"#;

const CONVERSATION_SESSIONS_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_server.conversation_threads
    ADD COLUMN is_default_direct_pair boolean NOT NULL DEFAULT true,
    ADD CHECK (thread_kind = 'direct' OR is_default_direct_pair);
DROP INDEX yichen_server.conversation_direct_pair_unique;
CREATE UNIQUE INDEX conversation_direct_pair_unique
    ON yichen_server.conversation_threads(workspace_id,direct_member_low_id,direct_member_high_id)
    WHERE thread_kind = 'direct' AND is_default_direct_pair;

CREATE TABLE yichen_server.conversation_session_entries (
    workspace_id character(32) NOT NULL,
    owner_actor_id character(32) NOT NULL,
    thread_id character(32) NOT NULL,
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 128),
    closed boolean NOT NULL DEFAULT false,
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    PRIMARY KEY (workspace_id, owner_actor_id, thread_id),
    FOREIGN KEY (workspace_id, owner_actor_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, thread_id)
        REFERENCES yichen_server.conversation_threads(workspace_id, thread_id) ON DELETE CASCADE
);
CREATE INDEX conversation_session_directory_idx
    ON yichen_server.conversation_session_entries(workspace_id, owner_actor_id, closed, thread_id);

CREATE TABLE yichen_server.conversation_session_mutations (
    workspace_id character(32) NOT NULL,
    owner_actor_id character(32) NOT NULL,
    mutation_id character(32) NOT NULL CHECK (mutation_id ~ '^[a-f0-9]{32}$'),
    request_fingerprint character(64) NOT NULL CHECK (request_fingerprint ~ '^[a-f0-9]{64}$'),
    receipt_json text NOT NULL,
    PRIMARY KEY (workspace_id, owner_actor_id, mutation_id),
    FOREIGN KEY (workspace_id, owner_actor_id)
        REFERENCES yichen_server.conversation_actors(workspace_id, actor_id) ON DELETE CASCADE
);
"#;

pub fn server_migration_set() -> Result<MigrationSet, PostgresRuntimeError> {
    MigrationSet::new(
        MigrationModuleId::new("yichen.server")?,
        vec![
            MigrationDefinition::new(1, MIGRATION_SQL)?,
            MigrationDefinition::new(2, SECURITY_MIGRATION_SQL)?,
            MigrationDefinition::new(3, CONTENT_EXPORT_MIGRATION_SQL)?,
            MigrationDefinition::new(4, SERVER_ACCESS_MIGRATION_SQL)?,
            MigrationDefinition::new(5, DEFAULT_FORUM_MIGRATION_SQL)?,
            MigrationDefinition::new(6, REMOTE_CAPABILITY_REPLAY_MIGRATION_SQL)?,
            MigrationDefinition::new(7, SESSION_CAPABILITY_MIGRATION_SQL)?,
            MigrationDefinition::new(8, ROLE_PERMISSION_MIGRATION_SQL)?,
            MigrationDefinition::new(9, OWNER_PRINCIPAL_SUPPORT_MIGRATION_SQL)?,
            MigrationDefinition::new(10, SERVER_CONVERSATION_MIGRATION_SQL)?,
            MigrationDefinition::new(11, SERVER_CONVERSATION_SETTINGS_MIGRATION_SQL)?,
            MigrationDefinition::new(12, SERVER_CONVERSATION_PIXEL_ROOM_PRESENCE_MIGRATION_SQL)?,
            MigrationDefinition::new(13, BEICHEN_CHAT_EXPORT_MIGRATION_SQL)?,
            MigrationDefinition::new(14, SERVER_CONVERSATION_ROLE_SNAPSHOT_MIGRATION_SQL)?,
            MigrationDefinition::new(15, SERVER_PIXEL_ROOM_MIGRATION_SQL)?,
            MigrationDefinition::new(16, SERVER_PIXEL_ROOM_RESOURCE_SCOPE_MIGRATION_SQL)?,
            MigrationDefinition::new(17, SERVER_PIXEL_ROOM_PRESENCE_WATERMARK_MIGRATION_SQL)?,
            MigrationDefinition::new(18, SERVER_MEMBER_PROFILE_MIGRATION_SQL)?,
            MigrationDefinition::new(19, FRAMEWORK_CONNECTOR_MIGRATION_SQL)?,
            MigrationDefinition::new(20, "ALTER TABLE yichen_server.workspaces ADD COLUMN public_description text CHECK (public_description IS NULL OR char_length(public_description) BETWEEN 1 AND 512);")?,
            MigrationDefinition::new(21, SERVER_PIXEL_ROOM_WORLD_MIGRATION_SQL)?,
            MigrationDefinition::new(22, SERVER_ACCOUNT_MIGRATION_SQL)?,
            MigrationDefinition::new(23, SERVER_PIXEL_ROOM_VIEW_LEASE_MIGRATION_SQL)?,
            MigrationDefinition::new(24, SERVER_PIXEL_ROOM_FORMAL_FORMAT_MIGRATION_SQL)?,
            MigrationDefinition::new(25, SERVER_CONVERSATION_GROUPS_MIGRATION_SQL)?,
            MigrationDefinition::new(26, "ALTER TABLE yichen_server.pixel_room_world_presence ADD COLUMN beichen_position_initialized boolean NOT NULL DEFAULT false; ALTER TABLE yichen_server.pixel_room_world_presence ADD COLUMN beichen_position_updated_at_unix_ms bigint NOT NULL DEFAULT 0 CHECK (beichen_position_updated_at_unix_ms>=0);")?,
            MigrationDefinition::new(27, SERVER_CONVERSATION_GUEST_RELAY_MIGRATION_SQL)?,
            MigrationDefinition::new(28, SERVER_PIXEL_ROOM_RETIRED_WORLD_CLEANUP_SQL)?,
            MigrationDefinition::new(29, SERVER_AUTHORIZATION_MIGRATION_SQL)?,
            MigrationDefinition::new(30, CONVERSATION_SCOPE_MIGRATION_SQL)?,
            MigrationDefinition::new(31, CONVERSATION_GROUP_RECEIPTS_MIGRATION_SQL)?,
            MigrationDefinition::new(32, CONVERSATION_PDI_RELAY_MIGRATION_SQL)?,
            MigrationDefinition::new(33, CONVERSATION_MEDIA_MIGRATION_SQL)?,
            MigrationDefinition::new(34, include_str!("conversation_files_migration.sql"))?,
            MigrationDefinition::new(35, include_str!("conversation_display_cache_migration.sql"))?,
            MigrationDefinition::new(36, CONVERSATION_SESSIONS_MIGRATION_SQL)?,
            MigrationDefinition::new(37, include_str!("conversation_publication_parts_migration.sql"))?,
        ],
    )?
    .with_apply_hooks(vec![MigrationApplyHook::new(
        15,
        OWNER_PRINCIPAL_BEFORE_PIXEL_ROOM_SQL,
    )?, MigrationApplyHook::new(24, SERVER_PIXEL_ROOM_RETIREMENT_GUARDS_SQL)?
        .with_completion_sql(SERVER_PIXEL_ROOM_RETIREMENT_GUARDS_COMPLETION_SQL)?])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerWorkspaceState {
    Provisioning,
    Active,
}

impl ServerWorkspaceState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Provisioning => "provisioning",
            Self::Active => "active",
        }
    }

    fn parse(value: &str) -> Result<Self, ServerStoreError> {
        match value {
            "provisioning" => Ok(Self::Provisioning),
            "active" => Ok(Self::Active),
            _ => Err(ServerStoreError::new(ServerStoreErrorKind::CorruptRecord)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerWorkspaceRecord {
    pub workspace_id: String,
    pub server_id: String,
    pub display_name: String,
    pub server_public_key: String,
    pub tls_certificate_sha256: String,
    pub license_expires_at_unix_ms: Option<u64>,
    pub state: ServerWorkspaceState,
    pub created_at_unix_ms: u64,
    pub activated_at_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerOwnerRecord {
    pub workspace_id: String,
    pub person_id: String,
    pub identity_public_key: String,
    pub device_id: String,
    pub device_public_key: String,
    pub bound_at_unix_ms: u64,
}

pub struct PostgresServerStore {
    client: Mutex<Client>,
}

impl PostgresServerStore {
    #[must_use]
    pub const fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn into_client(self) -> Result<Client, ServerStoreError> {
        self.client
            .into_inner()
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::Unavailable))
    }

    pub fn prepare(
        &self,
        workspace: &ServerWorkspaceRecord,
        owner: &ServerOwnerRecord,
    ) -> Result<(), ServerStoreError> {
        validate_workspace(workspace)?;
        validate_owner(owner)?;
        if workspace.state != ServerWorkspaceState::Provisioning
            || workspace.activated_at_unix_ms.is_some()
            || owner.workspace_id != workspace.workspace_id
        {
            return Err(ServerStoreError::new(ServerStoreErrorKind::InvalidInput));
        }
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::Unavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        transaction
            .execute("SELECT pg_advisory_xact_lock(90421094)", &[])
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        let existing = transaction
            .query_one("SELECT count(*) FROM yichen_server.workspaces", &[])
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?
            .get::<_, i64>(0);
        if existing != 0 {
            return Err(ServerStoreError::new(
                ServerStoreErrorKind::AlreadyInitialized,
            ));
        }
        transaction
            .execute(
                "INSERT INTO yichen_server.workspaces (
                    workspace_id, server_id, display_name, server_public_key,
                    tls_certificate_sha256, license_expires_at_unix_ms, state,
                    created_at_unix_ms, activated_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULL)",
                &[
                    &workspace.workspace_id,
                    &workspace.server_id,
                    &workspace.display_name,
                    &workspace.server_public_key,
                    &workspace.tls_certificate_sha256,
                    &workspace
                        .license_expires_at_unix_ms
                        .map(to_i64)
                        .transpose()?,
                    &workspace.state.as_str(),
                    &to_i64(workspace.created_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        transaction
            .execute(
                "INSERT INTO yichen_server.owners (
                    workspace_id, person_id, identity_public_key, device_id,
                    device_public_key, bound_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6)",
                &[
                    &owner.workspace_id,
                    &owner.person_id,
                    &owner.identity_public_key,
                    &owner.device_id,
                    &owner.device_public_key,
                    &to_i64(owner.bound_at_unix_ms)?,
                ],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        let created_at = to_i64(workspace.created_at_unix_ms)?;
        transaction
            .execute(
                "INSERT INTO yichen_server.policy_state (
                    workspace_id, policy_generation, updated_at_unix_ms
                 ) VALUES ($1, 1, $2)",
                &[&workspace.workspace_id, &created_at],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        transaction
            .execute(
                "INSERT INTO yichen_server.registration_policy (
                    workspace_id, revision, password_required, updated_at_unix_ms
                 ) VALUES ($1, 1, false, $2)",
                &[&workspace.workspace_id, &created_at],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        for (field_id, title, description, required, input_kind, sort_order) in [
            (
                "user_nickname",
                "用户昵称：",
                "用于服务器内显示的名称",
                true,
                "short_text",
                10_i32,
            ),
            (
                "application_reason",
                "申请原因：",
                "说明申请加入此服务器的原因",
                true,
                "long_text",
                20_i32,
            ),
        ] {
            transaction
                .execute(
                    "INSERT INTO yichen_server.registration_fields (
                        workspace_id, field_id, title, description, required,
                        input_kind, sort_order
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7)",
                    &[
                        &workspace.workspace_id,
                        &field_id,
                        &title,
                        &description,
                        &required,
                        &input_kind,
                        &sort_order,
                    ],
                )
                .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        }
        for (role_id, display_name, role_kind, rank) in [
            (
                "core_administrator",
                "核心管理员",
                "core_administrator",
                300_i32,
            ),
            ("administrator", "管理员", "administrator", 200_i32),
            ("member", "普通用户", "member", 100_i32),
        ] {
            transaction
                .execute(
                    "INSERT INTO yichen_server.server_roles (
                        workspace_id, role_id, display_name, role_kind, role_rank,
                        system_role, created_at_unix_ms, updated_at_unix_ms
                     ) VALUES ($1, $2, $3, $4, $5, true, $6, $7)",
                    &[
                        &workspace.workspace_id,
                        &role_id,
                        &display_name,
                        &role_kind,
                        &rank,
                        &created_at,
                        &created_at,
                    ],
                )
                .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
            transaction
                .execute(
                    "INSERT INTO yichen_server.user_groups (
                        workspace_id, group_id, display_name, system_group,
                        created_at_unix_ms, updated_at_unix_ms
                     ) VALUES ($1, $2, $3, true, $4, $5)",
                    &[
                        &workspace.workspace_id,
                        &role_id,
                        &display_name,
                        &created_at,
                        &created_at,
                    ],
                )
                .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        }
        transaction
            .execute(
                "INSERT INTO yichen_server.user_groups (
                    workspace_id, group_id, display_name, system_group,
                    created_at_unix_ms, updated_at_unix_ms
                 ) VALUES ($1, 'all_members', '全部成员', true, $2, $3)",
                &[&workspace.workspace_id, &created_at, &created_at],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        let owner_groups = "[\"all_members\",\"core_administrator\"]";
        transaction
            .execute(
                "INSERT INTO yichen_server.members (
                    member_id, workspace_id, server_id, person_id, display_name, role, status,
                    group_ids_json, policy_generation, created_at_unix_ms, updated_at_unix_ms,
                    primary_role_id
                 ) VALUES ($1, $1, $2, $3, '服务器所有者', 'owner', 'active',
                           $4, 1, $5, $5, 'core_administrator')",
                &[
                    &workspace.workspace_id,
                    &workspace.server_id,
                    &owner.person_id,
                    &owner_groups,
                    &created_at,
                ],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        transaction
            .execute(
                "INSERT INTO yichen_server.member_devices (
                    workspace_id, member_id, device_id, device_public_key, device_name,
                    device_type, status, added_at_unix_ms, revoked_at_unix_ms
                 ) VALUES ($1, $1, $2, $3, '服务器主人设备', 'desktop',
                           'allowed', $4, NULL)",
                &[
                    &workspace.workspace_id,
                    &owner.device_id,
                    &owner.device_public_key,
                    &created_at,
                ],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        for group_id in ["all_members", "core_administrator"] {
            transaction
                .execute(
                    "INSERT INTO yichen_server.member_group_memberships (
                        workspace_id, member_id, group_id
                     ) VALUES ($1, $1, $2)",
                    &[&workspace.workspace_id, &group_id],
                )
                .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        }
        transaction
            .execute(
                "INSERT INTO yichen_server.forum_settings (
                    workspace_id, enabled, updated_at_unix_ms
                 ) VALUES ($1, true, $2)",
                &[&workspace.workspace_id, &created_at],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        transaction
            .execute(
                "INSERT INTO yichen_server.conversation_settings (
                    workspace_id, public_history_visibility, updated_at_unix_ms
                 ) VALUES ($1, 'all_active_members', $2)",
                &[&workspace.workspace_id, &created_at],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        transaction
            .execute(
                "INSERT INTO yichen_server.workspace_content_exports (
                    workspace_id, content_id, enabled, updated_at_unix_ms
                 ) VALUES ($1, 'server.beichen_chat', false, $2)",
                &[&workspace.workspace_id, &created_at],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        transaction
            .execute(
                "INSERT INTO yichen_server.pixel_room_workspace_sequences (
                    workspace_id, last_sequence
                 ) VALUES ($1, 1)",
                &[&workspace.workspace_id],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        transaction
            .execute(
                "INSERT INTO yichen_server.pixel_room_system_presence (
                    workspace_id, actor_id, display_name, column_index, row_index,
                    activity, furniture_instance_id, status_text, updated_at_unix_ms
                 ) VALUES ($1, 'beichen', 'Beichen', 10, 5, 'status', NULL,
                           'Available', $2)",
                &[&workspace.workspace_id, &created_at],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        transaction
            .execute(
                "INSERT INTO yichen_server.workspace_content_exports (
                    workspace_id, content_id, enabled, updated_at_unix_ms,
                    allowed_role_ids_json
                 ) VALUES ($1, 'server.pixel_room', true, $2,
                           '[\"administrator\",\"core_administrator\",\"member\"]')",
                &[&workspace.workspace_id, &created_at],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        transaction
            .execute(
                "INSERT INTO yichen_server.forum_boards (
                    board_id, workspace_id, display_name, description, state, sort_order,
                    merged_into_board_id, created_at_unix_ms, updated_at_unix_ms
                 ) VALUES ($1, $1, '综合讨论', '服务器默认讨论版块',
                           'visible', 10, NULL, $2, $2)",
                &[&workspace.workspace_id, &created_at],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        transaction
            .execute(
                "INSERT INTO yichen_server.visibility_rules (
                    workspace_id, target_kind, target_id, allowed_role_ids_json,
                    policy_generation, updated_at_unix_ms
                 ) VALUES ($1, 'forum_board', $3,
                           '[\"administrator\",\"core_administrator\",\"member\"]', 1, $2)",
                &[
                    &workspace.workspace_id,
                    &created_at,
                    &workspace.workspace_id,
                ],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        transaction
            .commit()
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))
    }

    pub fn activate(
        &self,
        workspace_id: &str,
        activated_at_unix_ms: u64,
    ) -> Result<ServerWorkspaceRecord, ServerStoreError> {
        validate_hex(workspace_id, 32)?;
        if activated_at_unix_ms == 0 {
            return Err(ServerStoreError::new(ServerStoreErrorKind::InvalidInput));
        }
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::Unavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        let row = transaction
            .query_opt(
                "UPDATE yichen_server.workspaces
                 SET state = 'active', activated_at_unix_ms = $2
                 WHERE workspace_id = $1 AND state = 'provisioning'
                 RETURNING workspace_id, server_id, display_name, server_public_key,
                           tls_certificate_sha256, license_expires_at_unix_ms, state,
                           created_at_unix_ms, activated_at_unix_ms",
                &[&workspace_id, &to_i64(activated_at_unix_ms)?],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?
            .ok_or_else(|| ServerStoreError::new(ServerStoreErrorKind::StateConflict))?;
        let record = row_to_workspace(&row)?;
        transaction
            .commit()
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        Ok(record)
    }

    pub fn abort_provisioning(&self, workspace_id: &str) -> Result<(), ServerStoreError> {
        validate_hex(workspace_id, 32)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::Unavailable))?;
        client
            .execute(
                "DELETE FROM yichen_server.workspaces
                 WHERE workspace_id = $1 AND state = 'provisioning'",
                &[&workspace_id],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?;
        Ok(())
    }

    pub fn workspace(&self, workspace_id: &str) -> Result<ServerWorkspaceRecord, ServerStoreError> {
        validate_hex(workspace_id, 32)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::Unavailable))?;
        let row = client
            .query_opt(
                "SELECT workspace_id, server_id, display_name, server_public_key,
                        tls_certificate_sha256, license_expires_at_unix_ms, state,
                        created_at_unix_ms, activated_at_unix_ms
                 FROM yichen_server.workspaces WHERE workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?
            .ok_or_else(|| ServerStoreError::new(ServerStoreErrorKind::NotFound))?;
        row_to_workspace(&row)
    }

    pub fn owner(&self, workspace_id: &str) -> Result<ServerOwnerRecord, ServerStoreError> {
        validate_hex(workspace_id, 32)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::Unavailable))?;
        let row = client
            .query_opt(
                "SELECT workspace_id, person_id, identity_public_key, device_id,
                        device_public_key, bound_at_unix_ms
                 FROM yichen_server.owners WHERE workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(|_| ServerStoreError::new(ServerStoreErrorKind::DatabaseFailure))?
            .ok_or_else(|| ServerStoreError::new(ServerStoreErrorKind::NotFound))?;
        let record = ServerOwnerRecord {
            workspace_id: row.get(0),
            person_id: row.get(1),
            identity_public_key: row.get(2),
            device_id: row.get(3),
            device_public_key: row.get(4),
            bound_at_unix_ms: from_i64(row.get(5))?,
        };
        validate_owner(&record)?;
        Ok(record)
    }
}

fn row_to_workspace(row: &postgres::Row) -> Result<ServerWorkspaceRecord, ServerStoreError> {
    let record = ServerWorkspaceRecord {
        workspace_id: row.get(0),
        server_id: row.get(1),
        display_name: row.get(2),
        server_public_key: row.get(3),
        tls_certificate_sha256: row.get(4),
        license_expires_at_unix_ms: row.get::<_, Option<i64>>(5).map(from_i64).transpose()?,
        state: ServerWorkspaceState::parse(row.get(6))?,
        created_at_unix_ms: from_i64(row.get(7))?,
        activated_at_unix_ms: row.get::<_, Option<i64>>(8).map(from_i64).transpose()?,
    };
    validate_workspace(&record)?;
    Ok(record)
}

fn validate_workspace(record: &ServerWorkspaceRecord) -> Result<(), ServerStoreError> {
    validate_hex(&record.workspace_id, 32)?;
    validate_hex(&record.server_id, 32)?;
    validate_hex(&record.server_public_key, 64)?;
    validate_hex(&record.tls_certificate_sha256, 64)?;
    if !(1..=128).contains(&record.display_name.chars().count())
        || record.display_name.chars().any(char::is_control)
        || record.created_at_unix_ms == 0
        || record
            .license_expires_at_unix_ms
            .is_some_and(|expires_at| expires_at <= record.created_at_unix_ms)
        || (record.state == ServerWorkspaceState::Active) != record.activated_at_unix_ms.is_some()
    {
        return Err(ServerStoreError::new(ServerStoreErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_owner(record: &ServerOwnerRecord) -> Result<(), ServerStoreError> {
    validate_hex(&record.workspace_id, 32)?;
    validate_hex(&record.person_id, 64)?;
    validate_hex(&record.identity_public_key, 64)?;
    validate_hex(&record.device_id, 32)?;
    validate_hex(&record.device_public_key, 64)?;
    if record.bound_at_unix_ms == 0 {
        return Err(ServerStoreError::new(ServerStoreErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_hex(value: &str, length: usize) -> Result<(), ServerStoreError> {
    if value.len() != length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ServerStoreError::new(ServerStoreErrorKind::InvalidInput));
    }
    Ok(())
}

fn to_i64(value: u64) -> Result<i64, ServerStoreError> {
    i64::try_from(value).map_err(|_| ServerStoreError::new(ServerStoreErrorKind::InvalidInput))
}

fn from_i64(value: i64) -> Result<u64, ServerStoreError> {
    u64::try_from(value).map_err(|_| ServerStoreError::new(ServerStoreErrorKind::CorruptRecord))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerStoreErrorKind {
    InvalidInput,
    AlreadyInitialized,
    StateConflict,
    NotFound,
    CorruptRecord,
    DatabaseFailure,
    Unavailable,
}

pub struct ServerStoreError {
    kind: ServerStoreErrorKind,
}

impl ServerStoreError {
    const fn new(kind: ServerStoreErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ServerStoreErrorKind {
        self.kind
    }
}

impl fmt::Debug for ServerStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServerStoreError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ServerStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "server store failed ({:?})", self.kind)
    }
}

impl Error for ServerStoreError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_p17_history_and_incremental_migrations() {
        let migrations = server_migration_set().expect("server migrations");
        assert_eq!(
            migrations
                .migrations()
                .iter()
                .map(MigrationDefinition::version)
                .collect::<Vec<_>>(),
            (1..=36).collect::<Vec<_>>()
        );
        assert!(SECURITY_MIGRATION_SQL.contains("argon2id_v1"));
        assert!(SERVER_ACCOUNT_MIGRATION_SQL.contains("account_grants"));
        assert!(SERVER_ACCOUNT_MIGRATION_SQL.contains("account_managed"));
        assert!(SERVER_ACCOUNT_MIGRATION_SQL.contains("account_authorization_json"));
        assert!(SERVER_AUTHORIZATION_MIGRATION_SQL.contains("authorization_snapshot_immutable"));
        assert!(CONVERSATION_PDI_RELAY_MIGRATION_SQL.contains("relay_version smallint NOT NULL DEFAULT 2"));
        assert!(CONVERSATION_PDI_RELAY_MIGRATION_SQL.contains("pdi_server_exposed boolean NOT NULL DEFAULT false"));
        assert!(!CONVERSATION_PDI_RELAY_MIGRATION_SQL.contains("UPDATE yichen_server.conversation_guest_ai_deliveries"));
        assert!(!SERVER_AUTHORIZATION_MIGRATION_SQL.contains("UPDATE yichen_server.members"));
        assert!(!SERVER_AUTHORIZATION_MIGRATION_SQL.contains("UPDATE yichen_server.forum"));
        assert!(SECURITY_MIGRATION_SQL.contains("member_device_interactions"));
        assert!(CONTENT_EXPORT_MIGRATION_SQL.contains("workspace_content_exports"));
        assert!(SERVER_ACCESS_MIGRATION_SQL.contains("registration_policy"));
        assert!(SERVER_ACCESS_MIGRATION_SQL.contains("server_roles"));
        assert!(SERVER_ACCESS_MIGRATION_SQL.contains("allowed_role_ids_json"));
        assert!(DEFAULT_FORUM_MIGRATION_SQL.contains("综合讨论"));
        assert!(DEFAULT_FORUM_MIGRATION_SQL.contains("all_members"));
        assert!(REMOTE_CAPABILITY_REPLAY_MIGRATION_SQL.contains("remote_capability_replays"));
        assert!(REMOTE_CAPABILITY_REPLAY_MIGRATION_SQL.contains("workspace.capability.invoke"));
        assert!(SESSION_CAPABILITY_MIGRATION_SQL.contains("session_capabilities"));
        assert!(ROLE_PERMISSION_MIGRATION_SQL.contains("allowed_role_ids_json"));
        assert!(OWNER_PRINCIPAL_SUPPORT_MIGRATION_SQL.contains("all_members"));
        assert!(SERVER_CONVERSATION_MIGRATION_SQL.contains("conversation_messages"));
        assert!(SERVER_CONVERSATION_MIGRATION_SQL.contains("thread_sequence"));
        assert!(SERVER_CONVERSATION_SETTINGS_MIGRATION_SQL.contains("conversation_settings"));
        assert!(SERVER_CONVERSATION_SETTINGS_MIGRATION_SQL.contains("all_active_members"));
        assert!(
            SERVER_CONVERSATION_PIXEL_ROOM_PRESENCE_MIGRATION_SQL
                .contains("pixel_room_x_per_mille")
        );
        assert!(
            SERVER_CONVERSATION_PIXEL_ROOM_PRESENCE_MIGRATION_SQL.contains("BETWEEN 70 AND 930")
        );
        assert!(BEICHEN_CHAT_EXPORT_MIGRATION_SQL.contains("server.beichen_chat"));
        assert!(SERVER_CONVERSATION_ROLE_SNAPSHOT_MIGRATION_SQL.contains("author_role_kind"));
        assert!(
            SERVER_CONVERSATION_ROLE_SNAPSHOT_MIGRATION_SQL.contains("remote_capability_replays")
        );
        assert!(SERVER_PIXEL_ROOM_MIGRATION_SQL.contains("pixel_room_documents"));
        assert!(SERVER_PIXEL_ROOM_MIGRATION_SQL.contains("pixel_room_furniture_contents"));
        assert!(SERVER_PIXEL_ROOM_MIGRATION_SQL.contains("pixel_room_asset_upload_chunks"));
        assert!(SERVER_PIXEL_ROOM_MIGRATION_SQL.contains("server.pixel_room"));
        // Frozen from the exact p17 compiled source; do not regenerate from current SQL.
        let p17: Vec<(u32, String)> = serde_json::from_str(include_str!(
            "../tests/fixtures/p17_yichen_server_checksums.json"
        ))
        .expect("p17 migration checksums");
        assert_eq!(p17.len(), 35);
        for (migration, (version, checksum)) in migrations.migrations().iter().zip(p17) {
            assert_eq!(migration.version(), version);
            assert_eq!(
                migration.checksum(),
                checksum,
                "released p17 server migration {version} is immutable"
            );
        }
        assert!(
            OWNER_PRINCIPAL_BEFORE_PIXEL_ROOM_SQL
                .contains("server owner principal preparation did not converge")
        );
        assert!(OWNER_PRINCIPAL_BEFORE_PIXEL_ROOM_SQL.contains("Server owner device"));
        assert!(
            SERVER_PIXEL_ROOM_RESOURCE_SCOPE_MIGRATION_SQL.contains("workspace.resource.invoke")
        );
        assert!(
            SERVER_PIXEL_ROOM_RESOURCE_SCOPE_MIGRATION_SQL.contains("DROP CONSTRAINT IF EXISTS")
        );
        assert!(SERVER_PIXEL_ROOM_RESOURCE_SCOPE_MIGRATION_SQL.contains("NOT VALID"));
        assert!(
            SERVER_PIXEL_ROOM_PRESENCE_WATERMARK_MIGRATION_SQL
                .contains("expires_at_unix_ms >= updated_at_unix_ms")
        );
        assert!(
            SERVER_PIXEL_ROOM_VIEW_LEASE_MIGRATION_SQL.contains("pixel_room_world_presence_views")
        );
        assert!(
            SERVER_PIXEL_ROOM_VIEW_LEASE_MIGRATION_SQL
                .contains("PRIMARY KEY (workspace_id,member_id,actor_kind,view_id)")
        );
        assert!(SERVER_PIXEL_ROOM_VIEW_LEASE_MIGRATION_SQL.contains("character_action"));
    }
}
