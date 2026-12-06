use super::{
    Transaction, XingshiFormalError, XingshiFormalErrorKind, backup_database, backup_integrity,
};
use serde_json::Value;

pub(super) const PERSON_LIFECYCLE_CONFLICT: &str = "xingshi.restore.person_lifecycle_conflict";

fn lifecycle_conflict() -> XingshiFormalError {
    XingshiFormalError::with_diagnostic_code(
        XingshiFormalErrorKind::Conflict,
        PERSON_LIFECYCLE_CONFLICT,
    )
}

pub(super) fn guard_restore(
    transaction: &mut Transaction<'_>,
    table_name: &str,
    operation: &str,
    row: &Value,
    workspace_restore: bool,
) -> Result<(), XingshiFormalError> {
    match (table_name, operation) {
        ("relationship_person_identity_registry", "delete") => Err(lifecycle_conflict()),
        ("relationship_person_identity_registry", "snapshot" | "insert" | "update") => {
            restore_registry_lifecycle(transaction, operation, row, workspace_restore)
        }
        ("relationship_records", "snapshot" | "insert" | "update") => {
            let workspace_id = field(row, "workspace_id")?;
            let mut people = vec![field(row, "person_id")?];
            for edge in row
                .get("person_relationships_json")
                .and_then(Value::as_array)
                .ok_or_else(backup_integrity)?
            {
                people.push(field(edge, "target_person_id")?);
            }
            // Exact row repair may not rebuild edge projections. A shared
            // registry lock protects its authoritative references from a
            // concurrent deletion that would otherwise miss the new edge.
            let states = transaction.query(
                "SELECT lifecycle_status FROM yichen_xingshi.relationship_person_identity_registry
                 WHERE workspace_id=$1 AND person_id=ANY($2::text[]) ORDER BY person_id FOR SHARE",
                &[&workspace_id, &people],
            ).map_err(backup_database)?;
            if states
                .iter()
                .any(|state| state.get::<_, String>(0) == "tombstoned")
            {
                return Err(lifecycle_conflict());
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn restore_registry_lifecycle(
    transaction: &mut Transaction<'_>,
    operation: &str,
    row: &Value,
    workspace_restore: bool,
) -> Result<(), XingshiFormalError> {
    let workspace_id = field(row, "workspace_id")?;
    let person_id = field(row, "person_id")?;
    let source_retired = match field(row, "lifecycle_status")? {
        "tombstoned" => true,
        "active" => false,
        _ => return Err(backup_integrity()),
    };
    if source_retired && crate::self_identity::is_self_person(person_id) {
        return Err(lifecycle_conflict());
    }
    let current = transaction
        .query_opt(
            "SELECT lifecycle_status, identity_kind, created_at_unix_ms, tombstoned_at_unix_ms
         FROM yichen_xingshi.relationship_person_identity_registry
         WHERE workspace_id=$1 AND person_id=$2 FOR UPDATE",
            &[&workspace_id, &person_id],
        )
        .map_err(backup_database)?;
    let Some(current) = current else {
        return if source_retired && !workspace_restore {
            Err(lifecycle_conflict())
        } else {
            Ok(())
        };
    };
    let current_retired = current.get::<_, String>("lifecycle_status") == "tombstoned";
    if !current_retired && !source_retired {
        return Ok(()); // Existing immutable-row comparison still applies.
    }
    let birth = row
        .get("created_at_unix_ms")
        .and_then(Value::as_i64)
        .ok_or_else(backup_integrity)?;
    let retired_at = row.get("tombstoned_at_unix_ms").and_then(Value::as_i64);
    if !source_retired
        || current.get::<_, String>("identity_kind") != field(row, "identity_kind")?
        || current.get::<_, i64>("created_at_unix_ms") != birth
    {
        return Err(lifecycle_conflict());
    }
    if current_retired {
        return if current.get::<_, Option<i64>>("tombstoned_at_unix_ms") == retired_at {
            Ok(())
        } else {
            Err(lifecycle_conflict())
        };
    }
    if !workspace_restore || !matches!(operation, "snapshot" | "update") {
        return Err(lifecycle_conflict());
    }
    let retired_at = retired_at
        .filter(|time| *time >= birth)
        .ok_or_else(lifecycle_conflict)?;
    // The source transaction deleted its live row before retiring the PID.
    // Replay the one permitted transition, not a generic registry upsert.
    if transaction
        .execute(
            "UPDATE yichen_xingshi.relationship_person_identity_registry AS identity
         SET lifecycle_status='tombstoned', tombstoned_at_unix_ms=$3
         WHERE workspace_id=$1 AND person_id=$2 AND lifecycle_status='active'
           AND NOT EXISTS(SELECT 1 FROM yichen_xingshi.relationship_records AS relationship
                          WHERE relationship.workspace_id=identity.workspace_id
                            AND relationship.person_id=identity.person_id)",
            &[&workspace_id, &person_id, &retired_at],
        )
        .map_err(backup_database)?
        != 1
    {
        return Err(lifecycle_conflict());
    }
    Ok(())
}

pub(super) fn validate_workspace(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<(), XingshiFormalError> {
    // Run even for row-error restores: neither a partial replay nor rebuilt
    // projections can make a retired person a live subject again.
    let invalid: bool = transaction.query_one(
        "WITH retired AS (
             SELECT person_id FROM yichen_xingshi.relationship_person_identity_registry
             WHERE workspace_id=$1 AND lifecycle_status='tombstoned'
         ) SELECT
             EXISTS(SELECT 1 FROM retired JOIN yichen_xingshi.relationship_records AS relationship USING (person_id)
                    WHERE relationship.workspace_id=$1)
             OR EXISTS(SELECT 1 FROM yichen_xingshi.relationship_records AS relationship
                       JOIN retired ON relationship.person_relationships_json @>
                         jsonb_build_array(jsonb_build_object('target_person_id',retired.person_id))
                       WHERE relationship.workspace_id=$1)
             OR EXISTS(SELECT 1 FROM retired JOIN beichen_governance.installation_root_binding AS root USING (person_id)
                       WHERE root.workspace_id=$1)
             OR EXISTS(SELECT 1 FROM retired JOIN beichen_governance.external_core_admins AS core USING (person_id)
                       WHERE core.status <> 'removed')
             OR EXISTS(SELECT 1 FROM retired
                       JOIN beichen_governance.governance_proposals AS proposal
                         ON (proposal.target_principal_kind='person' AND proposal.target_principal_id=retired.person_id)
                         OR (proposal.requested_by_kind='person' AND proposal.requested_by_id=retired.person_id)
                       WHERE proposal.state IN ('pending','approved','applying','apply_failed'))
             OR EXISTS(SELECT 1 FROM retired JOIN beichen_governance.governance_proposal_voters AS voter
                         ON voter.principal_kind='person' AND voter.principal_id=retired.person_id
                       JOIN beichen_governance.governance_proposals AS proposal USING (proposal_id)
                       WHERE proposal.state IN ('pending','approved','applying','apply_failed'))",
        &[&workspace_id],
    ).map_err(backup_database)?.get(0);
    if invalid {
        Err(lifecycle_conflict())
    } else {
        Ok(())
    }
}

fn field<'a>(row: &'a Value, key: &str) -> Result<&'a str, XingshiFormalError> {
    row.get(key)
        .and_then(Value::as_str)
        .ok_or_else(backup_integrity)
}
