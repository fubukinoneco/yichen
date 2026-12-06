use super::{
    BusinessMutationRequest, MutationOutcome, Transaction, Value, XingshiFormalError,
    XingshiFormalErrorKind, database, integrity, invalid, kind, lock_row, outcome,
    relationship_channel_bindings_current, require_content_identity, row_revision, row_value,
};
use crate::governance::{STRANGER_GROUP_ID, lock_governance_state};

pub(super) fn delete_relationship(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    mutation_id: &str,
    request: &BusinessMutationRequest,
    now: i64,
) -> Result<MutationOutcome, XingshiFormalError> {
    let person_id = request.person_id.as_deref().ok_or_else(invalid)?;
    // Governance writers acquire this lock before relationship rows. Check
    // live proposal/permission references under the same lock and ordering.
    lock_governance_state(transaction)?;
    let row = lock_row(
        transaction,
        "relationship_records",
        "person_id",
        workspace_id,
        person_id,
    )?;
    require_content_identity(request, &row)?;
    let revision = row_revision(&row)?;
    let record_id = row
        .get("record_id")
        .and_then(Value::as_str)
        .ok_or_else(integrity)?;
    if row.get("person_id").and_then(Value::as_str) != Some(person_id) {
        return Err(integrity());
    }
    if crate::self_identity::is_self_person(person_id)
        || crate::self_identity::is_self_person(record_id)
        || row.get("creation_provenance_kind").and_then(Value::as_str) == Some("system_bootstrap")
        || row.get("permission_group_id").and_then(Value::as_str) != Some(STRANGER_GROUP_ID)
    {
        return Err(blocked("xingshi.business.person_delete_protected"));
    }

    // A row restore may write authoritative references without rebuilding the
    // edge projection. Its shared registry locks must serialize with this test
    // before we decide that the person has no live references.
    let registry_active = transaction
        .query_opt(
            "SELECT lifecycle_status = 'active'
             FROM yichen_xingshi.relationship_person_identity_registry
             WHERE workspace_id=$1 AND person_id=$2 FOR UPDATE",
            &[&workspace_id, &person_id],
        )
        .map_err(database)?
        .is_some_and(|identity| identity.get::<_, bool>(0));
    if !registry_active {
        return Err(blocked("xingshi.business.restore_error_requires_recovery"));
    }
    let channels: std::collections::BTreeMap<String, String> =
        row_value(&row, "channel_identity_index_json")?;
    if channels
        .iter()
        .any(|(key, account)| crate::store::is_native_device_binding(key, account))
    {
        return Err(blocked("xingshi.business.person_delete_native_identity"));
    }
    let account_keys = channels.keys().cloned().collect::<Vec<_>>();
    let dependencies = transaction.query_one(
        "SELECT
             EXISTS(SELECT 1 FROM beichen_governance.installation_root_binding
                    WHERE singleton AND workspace_id=$1 AND person_id=$3) AS installation_root,
             (EXISTS(SELECT 1 FROM beichen_governance.external_core_admins
                     WHERE person_id=$3 AND status <> 'removed')
              OR EXISTS(SELECT 1 FROM beichen_governance.governance_proposals AS proposal
                        WHERE proposal.state IN ('pending','approved','applying','apply_failed')
                          AND ((proposal.target_principal_kind='person' AND proposal.target_principal_id=$3)
                            OR (proposal.requested_by_kind='person' AND proposal.requested_by_id=$3)
                            OR EXISTS(SELECT 1 FROM beichen_governance.governance_proposal_voters AS voter
                                      WHERE voter.proposal_id=proposal.proposal_id
                                        AND voter.principal_kind='person' AND voter.principal_id=$3)))) AS governance,
             EXISTS(SELECT 1 FROM yichen_xingshi.social_organization_memberships
                    WHERE workspace_id=$1 AND person_record_id=$2) AS membership,
             (EXISTS(SELECT 1 FROM yichen_xingshi.relationship_person_edges
                     WHERE workspace_id=$1 AND target_record_id=$2)
              OR EXISTS(SELECT 1 FROM yichen_xingshi.relationship_records AS source
                        WHERE source.workspace_id=$1 AND source.record_id<>$2
                          AND source.person_relationships_json @>
                            jsonb_build_array(jsonb_build_object('target_person_id',$3::text)))) AS incoming,
             EXISTS(SELECT 1 FROM yichen_xingshi.relationship_person_edges
                    WHERE workspace_id=$1 AND source_record_id=$2) AS outgoing,
             EXISTS(SELECT 1 FROM yichen_xingshi.relationship_records AS other
                    WHERE other.workspace_id=$1 AND other.record_id<>$2
                      AND other.channel_identity_index_json ?| $4::text[]) AS duplicate_channel,
             EXISTS(SELECT 1 FROM yichen_xingshi.restore_row_errors
                    WHERE workspace_id=$1 AND table_name IN (
                        'relationship_records', 'relationship_person_identity_registry',
                        'social_organization_memberships', 'beichen_governance.installation_root_binding',
                        'beichen_governance.external_core_admins', 'beichen_governance.governance_proposals',
                        'beichen_governance.governance_proposal_voters')) AS uncertain_dependencies",
        &[&workspace_id, &record_id, &person_id, &account_keys],
    ).map_err(database)?;
    for (field, code) in [
        (
            "installation_root",
            "xingshi.business.person_delete_protected",
        ),
        (
            "governance",
            "xingshi.business.person_delete_governance_reference",
        ),
        (
            "uncertain_dependencies",
            "xingshi.business.restore_error_requires_recovery",
        ),
        (
            "membership",
            "xingshi.business.person_delete_organization_membership",
        ),
        (
            "incoming",
            "xingshi.business.person_delete_incoming_relationship",
        ),
        (
            "outgoing",
            "xingshi.business.person_delete_outgoing_relationship",
        ),
        (
            "duplicate_channel",
            "xingshi.business.person_delete_projection_mismatch",
        ),
    ] {
        if dependencies.get::<_, bool>(field) {
            return Err(blocked(code));
        }
    }
    if !row
        .get("person_relationships_json")
        .and_then(Value::as_array)
        .ok_or_else(integrity)?
        .is_empty()
    {
        return Err(blocked(
            "xingshi.business.person_delete_outgoing_relationship",
        ));
    }
    if !relationship_channel_bindings_current(
        transaction,
        workspace_id,
        record_id,
        person_id,
        channels.len(),
    )? {
        return Err(blocked(
            "xingshi.business.person_delete_projection_mismatch",
        ));
    }

    // Only the matching derived account bindings belong to this deletion.
    // Preserve the identity reservation and replay deletion before tombstoning.
    if transaction
        .execute(
            "DELETE FROM yichen_xingshi.relationship_records
         WHERE workspace_id=$1 AND record_id=$2 AND person_id=$3 AND revision=$4",
            &[&workspace_id, &record_id, &person_id, &revision],
        )
        .map_err(database)?
        != 1
    {
        return Err(kind(XingshiFormalErrorKind::Conflict));
    }
    if transaction
        .execute(
            "UPDATE yichen_xingshi.relationship_person_identity_registry
         SET lifecycle_status='tombstoned', tombstoned_at_unix_ms=GREATEST(created_at_unix_ms,$3)
         WHERE workspace_id=$1 AND person_id=$2 AND lifecycle_status='active'",
            &[&workspace_id, &person_id, &now],
        )
        .map_err(database)?
        != 1
    {
        return Err(integrity());
    }
    Ok(outcome(
        request,
        mutation_id,
        record_id.to_owned(),
        "deleted",
        Some(revision),
        None,
        Some(row),
    ))
}

fn blocked(code: &'static str) -> XingshiFormalError {
    XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::InvalidTransition, code)
}
