-- Module-four formal governance schema. This is PostgreSQL-only by design.
-- It stores governance facts and receipts, never M2 person/account truth,
-- candidate body bytes, passwords, verifiers, peppers, or secret references.

CREATE SCHEMA IF NOT EXISTS beichen_governance;

CREATE TABLE IF NOT EXISTS beichen_governance.governance_state (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    revision bigint NOT NULL CHECK (revision >= 1),
    beichen_core_enabled boolean NOT NULL DEFAULT false,
    updated_at timestamptz NOT NULL
);

INSERT INTO beichen_governance.governance_state (
    singleton, revision, beichen_core_enabled, updated_at
)
VALUES (true, 1, false, now())
ON CONFLICT (singleton) DO NOTHING;

CREATE TABLE IF NOT EXISTS beichen_governance.permission_groups (
    group_id text PRIMARY KEY CHECK (group_id ~ '^PGR_[0-9A-HJKMNP-TV-Z]{26}$'),
    display_name text NOT NULL CHECK (length(display_name) BETWEEN 1 AND 128),
    soft_prompt_description text NOT NULL CHECK (length(soft_prompt_description) <= 1024),
    builtin_kind text NULL CHECK (builtin_kind IN ('core_admin', 'normal_admin', 'user', 'blacklist', 'stranger')),
    group_revision bigint NOT NULL CHECK (group_revision >= 1),
    group_policy_manage boolean NOT NULL DEFAULT false,
    group_membership_assign boolean NOT NULL DEFAULT false,
    memory_privileged_maintain boolean NOT NULL DEFAULT false,
    connector_manage boolean NOT NULL DEFAULT false,
    restricted_data_access boolean NOT NULL DEFAULT false,
    communication_proactive_send boolean NOT NULL DEFAULT false,
    automation_manage boolean NOT NULL DEFAULT false,
    workspace_write boolean NOT NULL DEFAULT false,
    process_control boolean NOT NULL DEFAULT false,
    external_publish boolean NOT NULL DEFAULT false,
    thread_cross_control boolean NOT NULL DEFAULT false,
    system_maintenance boolean NOT NULL DEFAULT false,
    system_settings boolean NOT NULL DEFAULT false,
    UNIQUE (builtin_kind),
    CHECK (
        builtin_kind IS NULL
        OR (builtin_kind = 'core_admin' AND group_id = 'PGR_PJ4WTF0WABNMCQFPTHGVE0GR2W')
        OR (builtin_kind = 'normal_admin' AND group_id = 'PGR_WVD0EXE06D9D24CDTRYNR2CGSG')
        OR (builtin_kind = 'user' AND group_id = 'PGR_S1GJRTKJ9FVDTPN6J3Q0HSGNAQ')
        OR (builtin_kind = 'blacklist' AND group_id = 'PGR_69X8V9NE9W1DWMJWWYQKCGJ5NF')
        OR (builtin_kind = 'stranger' AND group_id = 'PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP')
    ),
    CHECK (
        group_id NOT IN (
            'PGR_PJ4WTF0WABNMCQFPTHGVE0GR2W',
            'PGR_WVD0EXE06D9D24CDTRYNR2CGSG',
            'PGR_S1GJRTKJ9FVDTPN6J3Q0HSGNAQ',
            'PGR_69X8V9NE9W1DWMJWWYQKCGJ5NF',
            'PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP'
        )
        OR (group_id = 'PGR_PJ4WTF0WABNMCQFPTHGVE0GR2W' AND builtin_kind = 'core_admin')
        OR (group_id = 'PGR_WVD0EXE06D9D24CDTRYNR2CGSG' AND builtin_kind = 'normal_admin')
        OR (group_id = 'PGR_S1GJRTKJ9FVDTPN6J3Q0HSGNAQ' AND builtin_kind = 'user')
        OR (group_id = 'PGR_69X8V9NE9W1DWMJWWYQKCGJ5NF' AND builtin_kind = 'blacklist')
        OR (group_id = 'PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP' AND builtin_kind = 'stranger')
    ),
    CONSTRAINT permission_groups_core_permissions_check CHECK (
        group_id <> 'PGR_PJ4WTF0WABNMCQFPTHGVE0GR2W'
        OR (
            builtin_kind = 'core_admin'
            AND group_policy_manage
            AND group_membership_assign
            AND memory_privileged_maintain
            AND connector_manage
            AND restricted_data_access
            AND automation_manage
            AND workspace_write
            AND process_control
            AND external_publish
            AND thread_cross_control
            AND system_maintenance
            AND system_settings
        )
    ),
    -- The fixed core group remains all-on and the stranger fallback remains
    -- all-off; other groups merely start empty. The legacy
    -- communication_proactive_send column is retained for old rows but is no
    -- longer a governance permission.
    CONSTRAINT permission_groups_stranger_permissions_check CHECK (
        group_id <> 'PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP'
        OR (
            builtin_kind = 'stranger'
            AND display_name = '陌生人组'
            AND soft_prompt_description = '尚未建立稳定社会关系。'
            AND NOT group_policy_manage
            AND NOT group_membership_assign
            AND NOT memory_privileged_maintain
            AND NOT connector_manage
            AND NOT restricted_data_access
            AND NOT automation_manage
            AND NOT workspace_write
            AND NOT process_control
            AND NOT external_publish
            AND NOT thread_cross_control
            AND NOT system_maintenance
            AND NOT system_settings
        )
    )
);

INSERT INTO beichen_governance.permission_groups (
    group_id,
    display_name,
    soft_prompt_description,
    builtin_kind,
    group_revision,
    group_policy_manage,
    group_membership_assign,
    memory_privileged_maintain,
    connector_manage,
    restricted_data_access,
    automation_manage,
    workspace_write,
    process_control,
    external_publish,
    thread_cross_control,
    system_maintenance,
    system_settings
)
VALUES (
    'PGR_PJ4WTF0WABNMCQFPTHGVE0GR2W',
    '核心管理员',
    '核心资格与实际治理流程由系统硬控制决定。',
    'core_admin',
    1,
    true, true, true, true, true, true,
    true, true, true, true, true, true
)
ON CONFLICT (group_id) DO NOTHING;

INSERT INTO beichen_governance.permission_groups (
    group_id, display_name, soft_prompt_description, builtin_kind, group_revision
)
VALUES
    (
        'PGR_WVD0EXE06D9D24CDTRYNR2CGSG',
        '普通管理员',
        '这是权限分组提示，不代表核心管理员资格。',
        'normal_admin',
        1
    ),
    (
        'PGR_S1GJRTKJ9FVDTPN6J3Q0HSGNAQ',
        '普通用户',
        '按普通交流与既有工具边界处理。',
        'user',
        1
    ),
    (
        'PGR_69X8V9NE9W1DWMJWWYQKCGJ5NF',
        '黑名单',
        '这是软提示分组，不等同于任何渠道拒收名单。',
        'blacklist',
        1
    ),
    (
        'PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP',
        '陌生人组',
        '尚未建立稳定社会关系。',
        'stranger',
        1
    )
ON CONFLICT (group_id) DO NOTHING;

-- M2 owns the actual person -> permission_group_id column. Do not add a
-- membership table here; external_core_admins merely references an M2 PID.
-- A production writer changes an active core record, the M2 core group, and
-- governance_state.revision in one PostgreSQL transaction.
-- The first external core row is inserted only after the installation's M2
-- root person and yichen-identity credential record both exist; it cannot be
-- seeded here because neither identifier is a governance-owned value.
CREATE TABLE IF NOT EXISTS beichen_governance.external_core_admins (
    identity_person_id char(64) NOT NULL UNIQUE CHECK (
        identity_person_id ~ '^[0-9a-f]{64}$'
    ),
    person_id text PRIMARY KEY CHECK (person_id ~ '^PID_'),
    status text NOT NULL CHECK (status IN ('pending', 'active', 'removed')),
    credential_state text NOT NULL CHECK (credential_state IN ('ready', 'locked', 'revoked')),
    credential_record_id text NOT NULL CHECK (credential_record_id ~ '^gcred[0-9a-f]{32}$'),
    credential_revision bigint NOT NULL CHECK (credential_revision >= 1),
    record_revision bigint NOT NULL CHECK (record_revision >= 1),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL
);

CREATE TABLE IF NOT EXISTS beichen_governance.governance_proposals (
    proposal_id text PRIMARY KEY,
    proposal_kind text NOT NULL CHECK (proposal_kind IN (
        'add_external_core_admin', 'remove_external_core_admin', 'persona_update',
        'work_mode_update', 'canvas_replace', 'beichen_core_switch'
    )),
    target_principal_kind text NULL CHECK (target_principal_kind IN ('person', 'software')),
    target_principal_id text NULL,
    target_identity_person_id char(64) NULL CHECK (
        target_identity_person_id ~ '^[0-9a-f]{64}$'
    ),
    desired_beichen_core_enabled boolean NULL,
    requested_by_kind text NULL CHECK (requested_by_kind IN ('person', 'software')),
    requested_by_id text NULL,
    candidate_ref text NOT NULL,
    candidate_sha256 char(64) NOT NULL CHECK (candidate_sha256 ~ '^[0-9a-f]{64}$'),
    candidate_byte_length bigint NOT NULL CHECK (candidate_byte_length >= 0),
    base_revision text NOT NULL,
    governance_revision bigint NOT NULL CHECK (governance_revision >= 1),
    vote_rule text NOT NULL CHECK (vote_rule IN ('unanimous', 'strict_two_thirds', 'all_voters_majority')),
    required_approvals integer NULL CHECK (required_approvals IS NULL OR required_approvals >= 1),
    state text NOT NULL CHECK (state IN ('pending', 'approved', 'rejected', 'expired', 'invalidated', 'applying', 'applied', 'apply_failed')),
    created_at timestamptz NOT NULL,
    deadline_at timestamptz NOT NULL CHECK (
        deadline_at = created_at + INTERVAL '168 hours'
    ),
    CHECK (
        (proposal_kind = 'add_external_core_admin'
            AND target_principal_kind = 'person'
            AND target_principal_id IS NOT NULL
            AND target_identity_person_id IS NOT NULL
            AND desired_beichen_core_enabled IS NULL)
        OR (proposal_kind = 'remove_external_core_admin'
            AND target_principal_kind = 'person'
            AND target_principal_id IS NOT NULL
            AND target_identity_person_id IS NULL
            AND desired_beichen_core_enabled IS NULL)
        OR (proposal_kind = 'beichen_core_switch'
            AND target_principal_kind = 'software'
            AND target_principal_id = 'beichen'
            AND target_identity_person_id IS NULL
            AND desired_beichen_core_enabled IS NOT NULL)
        OR (proposal_kind IN ('persona_update', 'work_mode_update', 'canvas_replace')
            AND target_principal_kind IS NULL
            AND target_principal_id IS NULL
            AND target_identity_person_id IS NULL
            AND desired_beichen_core_enabled IS NULL)
    ),
    CHECK (
        (proposal_kind IN ('add_external_core_admin', 'remove_external_core_admin', 'beichen_core_switch')
            AND vote_rule = 'unanimous'
            AND required_approvals IS NOT NULL)
        OR (proposal_kind IN ('persona_update', 'work_mode_update')
            AND vote_rule = 'strict_two_thirds'
            AND required_approvals IS NOT NULL)
        OR (proposal_kind = 'canvas_replace'
            AND vote_rule = 'all_voters_majority'
            AND required_approvals IS NULL)
    )
);

CREATE TABLE IF NOT EXISTS beichen_governance.governance_proposal_voters (
    proposal_id text NOT NULL REFERENCES beichen_governance.governance_proposals(proposal_id) ON DELETE RESTRICT,
    principal_kind text NOT NULL CHECK (principal_kind IN ('person', 'software')),
    principal_id text NOT NULL,
    ordinal integer NOT NULL CHECK (ordinal >= 0),
    PRIMARY KEY (proposal_id, principal_kind, principal_id),
    UNIQUE (proposal_id, ordinal)
);

CREATE TABLE IF NOT EXISTS beichen_governance.governance_votes (
    proposal_id text NOT NULL REFERENCES beichen_governance.governance_proposals(proposal_id) ON DELETE RESTRICT,
    principal_kind text NOT NULL CHECK (principal_kind IN ('person', 'software')),
    principal_id text NOT NULL,
    decision text NOT NULL CHECK (decision IN ('yes', 'no')),
    reauth_receipt_id text NULL,
    cast_at timestamptz NOT NULL,
    PRIMARY KEY (proposal_id, principal_kind, principal_id)
);

CREATE UNIQUE INDEX IF NOT EXISTS governance_votes_reauth_receipt_once
    ON beichen_governance.governance_votes (reauth_receipt_id)
    WHERE reauth_receipt_id IS NOT NULL;

-- Insert is the atomic single-use consume operation after the protected Rust
-- Credential Host has verified the signature and bindings.
CREATE TABLE IF NOT EXISTS beichen_governance.consumed_reauth_receipts (
    receipt_id text PRIMARY KEY,
    proposal_id text NOT NULL REFERENCES beichen_governance.governance_proposals(proposal_id) ON DELETE RESTRICT,
    person_id text NOT NULL CHECK (person_id ~ '^PID_'),
    candidate_sha256 char(64) NOT NULL CHECK (candidate_sha256 ~ '^[0-9a-f]{64}$'),
    decision text NOT NULL CHECK (decision IN ('yes', 'no')),
    credential_revision bigint NOT NULL CHECK (credential_revision >= 1),
    governance_revision bigint NOT NULL CHECK (governance_revision >= 1),
    consumed_at timestamptz NOT NULL
);

CREATE TABLE IF NOT EXISTS beichen_governance.governance_apply_receipts (
    proposal_id text PRIMARY KEY REFERENCES beichen_governance.governance_proposals(proposal_id) ON DELETE RESTRICT,
    receipt_id text NOT NULL UNIQUE,
    candidate_sha256 char(64) NOT NULL CHECK (candidate_sha256 ~ '^[0-9a-f]{64}$'),
    governance_revision bigint NOT NULL CHECK (governance_revision >= 1),
    outcome text NOT NULL CHECK (outcome IN ('applied', 'failed')),
    owner_receipt_sha256 char(64) NOT NULL CHECK (owner_receipt_sha256 ~ '^[0-9a-f]{64}$'),
    recorded_at timestamptz NOT NULL
);
