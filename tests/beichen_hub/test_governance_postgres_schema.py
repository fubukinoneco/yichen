from pathlib import Path

from core.beichen_hub.governance import (
    BLACKLIST_GROUP_ID,
    CORE_ADMIN_GROUP_ID,
    NORMAL_ADMIN_GROUP_ID,
    STRANGER_GROUP_ID,
    USER_GROUP_ID,
)


def test_governance_schema_is_postgres_formal_truth_without_duplicate_membership() -> None:
    schema = (
        Path(__file__).resolve().parents[2]
        / "core"
        / "beichen_hub"
        / "governance"
        / "postgres_schema.sql"
    ).read_text(encoding="utf-8")

    assert "CREATE SCHEMA IF NOT EXISTS beichen_governance" in schema
    assert "sqlite" not in schema.lower()
    assert "person_group_membership" not in schema
    assert "relationship_account_bindings" not in schema
    assert "consumed_reauth_receipts" in schema
    assert "credential_record_id" in schema
    assert "credential_revision" in schema
    assert "target_identity_person_id" in schema
    assert "INTERVAL '168 hours'" in schema
    assert "PRIMARY KEY (proposal_id, principal_kind, principal_id)" in schema
    # This column remains only as an inert compatibility field for old rows;
    # it must not participate in fixed-group constraints or new seed writes.
    assert "communication_proactive_send boolean NOT NULL DEFAULT false" in schema
    assert "AND communication_proactive_send" not in schema
    assert "communication_proactive_send,\n    automation_manage" not in schema
    assert "permission_groups_core_permissions_check" in schema
    assert "permission_groups_stranger_permissions_check" in schema
    for group_id in (
        CORE_ADMIN_GROUP_ID,
        NORMAL_ADMIN_GROUP_ID,
        USER_GROUP_ID,
        BLACKLIST_GROUP_ID,
        STRANGER_GROUP_ID,
    ):
        assert group_id in schema
    for permission_column in (
        "group_policy_manage",
        "group_membership_assign",
        "memory_privileged_maintain",
        "connector_manage",
        "restricted_data_access",
        "communication_proactive_send",
        "automation_manage",
        "workspace_write",
        "process_control",
        "external_publish",
        "thread_cross_control",
        "system_maintenance",
        "system_settings",
    ):
        assert permission_column in schema
