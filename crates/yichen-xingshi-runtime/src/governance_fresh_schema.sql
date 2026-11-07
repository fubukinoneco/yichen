-- Current Beichen governance schema for a fresh test database.
-- Governance owns policy, votes, immutable receipts, and audit facts. Person
-- identity and relationship membership remain owned by yichen_xingshi.

CREATE SCHEMA beichen_governance;

CREATE TABLE beichen_governance.governance_state (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    revision bigint NOT NULL CHECK (revision >= 1),
    beichen_core_enabled boolean NOT NULL DEFAULT false,
    updated_at timestamptz NOT NULL
);

CREATE TABLE beichen_governance.permission_groups (
    group_id text PRIMARY KEY CHECK (group_id ~ '^PGR_[0-9A-HJKMNP-TV-Z]{26}$'),
    display_name text NOT NULL CHECK (length(display_name) BETWEEN 1 AND 128),
    soft_prompt_description text NOT NULL CHECK (length(soft_prompt_description) <= 1024),
    builtin_kind text UNIQUE CHECK (
        builtin_kind IN ('core_admin', 'normal_admin', 'user', 'blacklist', 'stranger')
    ),
    group_revision bigint NOT NULL CHECK (group_revision >= 1),
    group_policy_manage boolean NOT NULL DEFAULT false,
    group_membership_assign boolean NOT NULL DEFAULT false,
    memory_privileged_maintain boolean NOT NULL DEFAULT false,
    connector_manage boolean NOT NULL DEFAULT false,
    restricted_data_access boolean NOT NULL DEFAULT false,
    automation_manage boolean NOT NULL DEFAULT false,
    workspace_write boolean NOT NULL DEFAULT false,
    process_control boolean NOT NULL DEFAULT false,
    external_publish boolean NOT NULL DEFAULT false,
    thread_cross_control boolean NOT NULL DEFAULT false,
    system_maintenance boolean NOT NULL DEFAULT false,
    system_settings boolean NOT NULL DEFAULT false,
    CONSTRAINT permission_groups_builtin_identity_check CHECK (
        builtin_kind IS NULL
        OR (builtin_kind = 'core_admin'
            AND group_id = 'PGR_PJ4WTF0WABNMCQFPTHGVE0GR2W')
        OR (builtin_kind = 'normal_admin'
            AND group_id = 'PGR_WVD0EXE06D9D24CDTRYNR2CGSG')
        OR (builtin_kind = 'user'
            AND group_id = 'PGR_S1GJRTKJ9FVDTPN6J3Q0HSGNAQ')
        OR (builtin_kind = 'blacklist'
            AND group_id = 'PGR_69X8V9NE9W1DWMJWWYQKCGJ5NF')
        OR (builtin_kind = 'stranger'
            AND group_id = 'PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP')
    ),
    CONSTRAINT permission_groups_reserved_identity_check CHECK (
        group_id NOT IN (
            'PGR_PJ4WTF0WABNMCQFPTHGVE0GR2W',
            'PGR_WVD0EXE06D9D24CDTRYNR2CGSG',
            'PGR_S1GJRTKJ9FVDTPN6J3Q0HSGNAQ',
            'PGR_69X8V9NE9W1DWMJWWYQKCGJ5NF',
            'PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP'
        )
        OR (group_id = 'PGR_PJ4WTF0WABNMCQFPTHGVE0GR2W'
            AND builtin_kind = 'core_admin')
        OR (group_id = 'PGR_WVD0EXE06D9D24CDTRYNR2CGSG'
            AND builtin_kind = 'normal_admin')
        OR (group_id = 'PGR_S1GJRTKJ9FVDTPN6J3Q0HSGNAQ'
            AND builtin_kind = 'user')
        OR (group_id = 'PGR_69X8V9NE9W1DWMJWWYQKCGJ5NF'
            AND builtin_kind = 'blacklist')
        OR (group_id = 'PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP'
            AND builtin_kind = 'stranger')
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

CREATE TABLE beichen_governance.external_core_admins (
    identity_person_id char(64) NOT NULL UNIQUE CHECK (
        identity_person_id ~ '^[0-9a-f]{64}$'
    ),
    person_id text PRIMARY KEY CHECK (person_id ~ '^PID_'),
    status text NOT NULL CHECK (status IN ('pending', 'active', 'removed')),
    credential_state text NOT NULL CHECK (
        credential_state IN ('ready', 'locked', 'revoked')
    ),
    credential_record_id text NOT NULL CHECK (
        credential_record_id ~ '^gcred[0-9a-f]{32}$'
    ),
    credential_revision bigint NOT NULL CHECK (credential_revision >= 1),
    record_revision bigint NOT NULL CHECK (record_revision >= 1),
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL
);

CREATE TABLE beichen_governance.installation_root_binding (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    yichen_identity_id char(64) NOT NULL UNIQUE CHECK (
        yichen_identity_id ~ '^[0-9a-f]{64}$'
    ),
    workspace_id text NOT NULL,
    person_id text NOT NULL CHECK (person_id ~ '^PID_'),
    bound_at timestamptz NOT NULL,
    FOREIGN KEY (workspace_id, person_id)
        REFERENCES yichen_xingshi.relationship_person_identity_registry(workspace_id, person_id)
        ON DELETE RESTRICT
);

CREATE TABLE beichen_governance.governance_proposals (
    proposal_id text PRIMARY KEY,
    proposal_kind text NOT NULL CHECK (proposal_kind IN (
        'add_external_core_admin', 'remove_external_core_admin', 'persona_update',
        'work_mode_update', 'canvas_replace', 'beichen_core_switch'
    )),
    target_principal_kind text CHECK (target_principal_kind IN ('person', 'software')),
    target_principal_id text,
    target_identity_person_id char(64) CHECK (
        target_identity_person_id ~ '^[0-9a-f]{64}$'
    ),
    desired_beichen_core_enabled boolean,
    requested_by_kind text CHECK (requested_by_kind IN ('person', 'software')),
    requested_by_id text,
    reason text NOT NULL DEFAULT '',
    candidate_ref text NOT NULL,
    candidate_sha256 char(64) NOT NULL CHECK (candidate_sha256 ~ '^[0-9a-f]{64}$'),
    candidate_byte_length bigint NOT NULL CHECK (candidate_byte_length >= 0),
    base_revision text NOT NULL,
    governance_revision bigint NOT NULL CHECK (governance_revision >= 1),
    vote_rule text NOT NULL CHECK (
        vote_rule IN ('unanimous', 'strict_two_thirds', 'all_voters_majority')
    ),
    required_approvals integer CHECK (required_approvals >= 1),
    state text NOT NULL CHECK (state IN (
        'pending', 'approved', 'rejected', 'expired', 'invalidated',
        'applying', 'applied', 'apply_failed'
    )),
    created_at timestamptz NOT NULL,
    deadline_at timestamptz NOT NULL CHECK (
        deadline_at = created_at + INTERVAL '168 hours'
    ),
    removal_destination_group_id text,
    CONSTRAINT governance_proposals_target_shape_check CHECK (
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
    CONSTRAINT governance_proposals_vote_shape_check CHECK (
        (proposal_kind IN (
                'add_external_core_admin', 'remove_external_core_admin',
                'beichen_core_switch'
            )
            AND vote_rule = 'unanimous'
            AND required_approvals IS NOT NULL)
        OR (proposal_kind IN ('persona_update', 'work_mode_update')
            AND vote_rule = 'strict_two_thirds'
            AND required_approvals IS NOT NULL)
        OR (proposal_kind = 'canvas_replace'
            AND vote_rule = 'all_voters_majority'
            AND required_approvals IS NULL)
    ),
    CONSTRAINT governance_proposals_removal_destination_check CHECK (
        (proposal_kind = 'remove_external_core_admin'
            AND removal_destination_group_id IS NOT NULL
            AND removal_destination_group_id <> 'PGR_PJ4WTF0WABNMCQFPTHGVE0GR2W')
        OR (proposal_kind <> 'remove_external_core_admin'
            AND removal_destination_group_id IS NULL)
    )
);

CREATE INDEX governance_proposals_state_deadline
    ON beichen_governance.governance_proposals(state, deadline_at, proposal_id);

CREATE TABLE beichen_governance.governance_proposal_voters (
    proposal_id text NOT NULL REFERENCES beichen_governance.governance_proposals(proposal_id)
        ON DELETE RESTRICT,
    principal_kind text NOT NULL CHECK (principal_kind IN ('person', 'software')),
    principal_id text NOT NULL,
    ordinal integer NOT NULL CHECK (ordinal >= 0),
    PRIMARY KEY (proposal_id, principal_kind, principal_id),
    UNIQUE (proposal_id, ordinal)
);

CREATE TABLE beichen_governance.governance_votes (
    proposal_id text NOT NULL REFERENCES beichen_governance.governance_proposals(proposal_id)
        ON DELETE RESTRICT,
    principal_kind text NOT NULL CHECK (principal_kind IN ('person', 'software')),
    principal_id text NOT NULL,
    decision text NOT NULL CHECK (decision IN ('yes', 'no')),
    reauth_receipt_id text,
    cast_at timestamptz NOT NULL,
    PRIMARY KEY (proposal_id, principal_kind, principal_id)
);

CREATE UNIQUE INDEX governance_votes_reauth_receipt_once
    ON beichen_governance.governance_votes (reauth_receipt_id)
    WHERE reauth_receipt_id IS NOT NULL;

CREATE TABLE beichen_governance.consumed_reauth_receipts (
    receipt_id text PRIMARY KEY,
    proposal_id text NOT NULL REFERENCES beichen_governance.governance_proposals(proposal_id)
        ON DELETE RESTRICT,
    person_id text NOT NULL CHECK (person_id ~ '^PID_'),
    candidate_sha256 char(64) NOT NULL CHECK (candidate_sha256 ~ '^[0-9a-f]{64}$'),
    decision text NOT NULL CHECK (decision IN ('yes', 'no')),
    credential_revision bigint NOT NULL CHECK (credential_revision >= 1),
    governance_revision bigint NOT NULL CHECK (governance_revision >= 1),
    consumed_at timestamptz NOT NULL
);

CREATE TABLE beichen_governance.governance_apply_receipts (
    proposal_id text PRIMARY KEY REFERENCES beichen_governance.governance_proposals(proposal_id)
        ON DELETE RESTRICT,
    receipt_id text NOT NULL UNIQUE,
    candidate_sha256 char(64) NOT NULL CHECK (candidate_sha256 ~ '^[0-9a-f]{64}$'),
    governance_revision bigint NOT NULL CHECK (governance_revision >= 1),
    outcome text NOT NULL CHECK (outcome IN ('applied', 'failed')),
    owner_receipt_sha256 char(64) NOT NULL CHECK (owner_receipt_sha256 ~ '^[0-9a-f]{64}$'),
    recorded_at timestamptz NOT NULL
);

CREATE TABLE beichen_governance.governance_override_events (
    event_id text PRIMARY KEY,
    actor_person_id text NOT NULL CHECK (actor_person_id ~ '^PID_'),
    action_kind text NOT NULL CHECK (action_kind IN (
        'set_beichen_core_enabled', 'force_add_external_core_admin'
    )),
    target_person_id text CHECK (target_person_id IS NULL OR target_person_id ~ '^PID_'),
    reason text NOT NULL CHECK (char_length(btrim(reason)) BETWEEN 1 AND 2048),
    governance_revision bigint NOT NULL CHECK (governance_revision >= 1),
    created_at timestamptz NOT NULL
);

INSERT INTO beichen_governance.governance_state (
    singleton, revision, beichen_core_enabled, updated_at
) VALUES (true, 1, false, now());

INSERT INTO beichen_governance.permission_groups (
    group_id, display_name, soft_prompt_description, builtin_kind, group_revision,
    group_policy_manage, group_membership_assign, memory_privileged_maintain,
    connector_manage, restricted_data_access, automation_manage, workspace_write,
    process_control, external_publish, thread_cross_control, system_maintenance,
    system_settings
) VALUES (
    'PGR_PJ4WTF0WABNMCQFPTHGVE0GR2W',
    '核心管理员',
    '核心资格与实际治理流程由系统硬控制决定。',
    'core_admin',
    1,
    true, true, true, true, true, true,
    true, true, true, true, true, true
);

INSERT INTO beichen_governance.permission_groups (
    group_id, display_name, soft_prompt_description, builtin_kind, group_revision
) VALUES
    (
        'PGR_WVD0EXE06D9D24CDTRYNR2CGSG', '普通管理员',
        '这是权限分组提示，不代表核心管理员资格。', 'normal_admin', 1
    ),
    (
        'PGR_S1GJRTKJ9FVDTPN6J3Q0HSGNAQ', '普通用户',
        '按普通交流与既有工具边界处理。', 'user', 1
    ),
    (
        'PGR_69X8V9NE9W1DWMJWWYQKCGJ5NF', '黑名单',
        '这是软提示分组，不等同于任何渠道拒收名单。', 'blacklist', 1
    ),
    (
        'PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP', '陌生人组',
        '尚未建立稳定社会关系。', 'stranger', 1
    );

CREATE FUNCTION beichen_governance.protect_installation_root_binding()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'installation root binding is immutable';
END;
$$;

CREATE TRIGGER installation_root_binding_immutable
BEFORE UPDATE OR DELETE ON beichen_governance.installation_root_binding
FOR EACH ROW EXECUTE FUNCTION beichen_governance.protect_installation_root_binding();

CREATE FUNCTION beichen_governance.protect_governance_proposal_binding()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.proposal_id <> NEW.proposal_id
       OR OLD.proposal_kind <> NEW.proposal_kind
       OR OLD.target_principal_kind IS DISTINCT FROM NEW.target_principal_kind
       OR OLD.target_principal_id IS DISTINCT FROM NEW.target_principal_id
       OR OLD.target_identity_person_id IS DISTINCT FROM NEW.target_identity_person_id
       OR OLD.desired_beichen_core_enabled IS DISTINCT FROM NEW.desired_beichen_core_enabled
       OR OLD.requested_by_kind IS DISTINCT FROM NEW.requested_by_kind
       OR OLD.requested_by_id IS DISTINCT FROM NEW.requested_by_id
       OR OLD.reason <> NEW.reason
       OR OLD.candidate_ref <> NEW.candidate_ref
       OR OLD.candidate_sha256 <> NEW.candidate_sha256
       OR OLD.candidate_byte_length <> NEW.candidate_byte_length
       OR OLD.base_revision <> NEW.base_revision
       OR OLD.governance_revision <> NEW.governance_revision
       OR OLD.vote_rule <> NEW.vote_rule
       OR OLD.required_approvals IS DISTINCT FROM NEW.required_approvals
       OR OLD.created_at <> NEW.created_at
       OR OLD.deadline_at <> NEW.deadline_at
       OR OLD.removal_destination_group_id IS DISTINCT FROM NEW.removal_destination_group_id THEN
        RAISE EXCEPTION 'governance proposal binding is immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER governance_proposal_binding_immutable
BEFORE UPDATE ON beichen_governance.governance_proposals
FOR EACH ROW EXECUTE FUNCTION beichen_governance.protect_governance_proposal_binding();

CREATE FUNCTION beichen_governance.record_backup_change()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    payload jsonb;
    workspace text;
    stable_key text;
BEGIN
    IF TG_OP = 'DELETE' THEN
        payload := to_jsonb(OLD);
    ELSE
        payload := to_jsonb(NEW);
    END IF;

    IF TG_TABLE_NAME = 'installation_root_binding' THEN
        workspace := payload ->> 'workspace_id';
    ELSE
        SELECT workspace_id INTO workspace
        FROM beichen_governance.installation_root_binding
        WHERE singleton;
    END IF;
    IF workspace IS NULL OR workspace = '' THEN
        RAISE EXCEPTION 'governance backup change lacks installation workspace for table %',
            TG_TABLE_NAME;
    END IF;

    stable_key := CASE TG_TABLE_NAME
        WHEN 'governance_state' THEN payload ->> 'singleton'
        WHEN 'permission_groups' THEN payload ->> 'group_id'
        WHEN 'installation_root_binding' THEN payload ->> 'singleton'
        WHEN 'external_core_admins' THEN payload ->> 'person_id'
        WHEN 'governance_proposals' THEN payload ->> 'proposal_id'
        WHEN 'governance_proposal_voters' THEN jsonb_build_array(
            payload ->> 'proposal_id', payload ->> 'principal_kind', payload ->> 'principal_id'
        )::text
        WHEN 'governance_votes' THEN jsonb_build_array(
            payload ->> 'proposal_id', payload ->> 'principal_kind', payload ->> 'principal_id'
        )::text
        WHEN 'consumed_reauth_receipts' THEN payload ->> 'receipt_id'
        WHEN 'governance_apply_receipts' THEN payload ->> 'proposal_id'
        ELSE NULL
    END;
    IF stable_key IS NULL OR stable_key = '' THEN
        RAISE EXCEPTION 'governance backup change lacks stable key for table %', TG_TABLE_NAME;
    END IF;

    IF TG_TABLE_NAME = 'installation_root_binding' AND TG_OP = 'INSERT' THEN
        DELETE FROM yichen_xingshi.incremental_backup_cursors
        WHERE workspace_id = workspace;
    END IF;

    DELETE FROM yichen_xingshi.backup_change_ledger AS ledger
    WHERE ledger.workspace_id = workspace
      AND ledger.table_name = 'beichen_governance.' || TG_TABLE_NAME
      AND ledger.row_key = stable_key
      AND ledger.change_seq > COALESCE((
          SELECT cursor.last_change_seq
          FROM yichen_xingshi.incremental_backup_cursors AS cursor
          WHERE cursor.workspace_id = workspace
      ), 0);

    INSERT INTO yichen_xingshi.backup_change_ledger (
        workspace_id, table_name, operation, row_key, row_json, changed_at_unix_ms
    ) VALUES (
        workspace,
        'beichen_governance.' || TG_TABLE_NAME,
        lower(TG_OP),
        stable_key,
        payload,
        floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint
    );
    RETURN COALESCE(NEW, OLD);
END;
$$;

CREATE TRIGGER governance_backup_change
AFTER INSERT OR UPDATE OR DELETE ON beichen_governance.governance_state
FOR EACH ROW EXECUTE FUNCTION beichen_governance.record_backup_change();
CREATE TRIGGER governance_backup_change
AFTER INSERT OR UPDATE OR DELETE ON beichen_governance.permission_groups
FOR EACH ROW EXECUTE FUNCTION beichen_governance.record_backup_change();
CREATE TRIGGER governance_backup_change
AFTER INSERT OR UPDATE OR DELETE ON beichen_governance.installation_root_binding
FOR EACH ROW EXECUTE FUNCTION beichen_governance.record_backup_change();
CREATE TRIGGER governance_backup_change
AFTER INSERT OR UPDATE OR DELETE ON beichen_governance.external_core_admins
FOR EACH ROW EXECUTE FUNCTION beichen_governance.record_backup_change();
CREATE TRIGGER governance_backup_change
AFTER INSERT OR UPDATE OR DELETE ON beichen_governance.governance_proposals
FOR EACH ROW EXECUTE FUNCTION beichen_governance.record_backup_change();
CREATE TRIGGER governance_backup_change
AFTER INSERT OR UPDATE OR DELETE ON beichen_governance.governance_proposal_voters
FOR EACH ROW EXECUTE FUNCTION beichen_governance.record_backup_change();
CREATE TRIGGER governance_backup_change
AFTER INSERT OR UPDATE OR DELETE ON beichen_governance.governance_votes
FOR EACH ROW EXECUTE FUNCTION beichen_governance.record_backup_change();
CREATE TRIGGER governance_backup_change
AFTER INSERT OR UPDATE OR DELETE ON beichen_governance.consumed_reauth_receipts
FOR EACH ROW EXECUTE FUNCTION beichen_governance.record_backup_change();
CREATE TRIGGER governance_backup_change
AFTER INSERT OR UPDATE OR DELETE ON beichen_governance.governance_apply_receipts
FOR EACH ROW EXECUTE FUNCTION beichen_governance.record_backup_change();
