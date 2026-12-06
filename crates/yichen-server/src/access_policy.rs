use postgres::Transaction;

pub(crate) fn current_policy_generation(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<Option<u64>, postgres::Error> {
    transaction
        .query_opt(
            "SELECT policy_generation FROM yichen_server.policy_state
             WHERE workspace_id = $1 FOR UPDATE",
            &[&workspace_id],
        )
        .map(|row| row.and_then(|row| u64::try_from(row.get::<_, i64>(0)).ok()))
}

#[must_use]
pub(crate) fn role_is_allowed(primary_role_id: &str, allowed_role_ids: &[String]) -> bool {
    allowed_role_ids
        .binary_search_by(|allowed| allowed.as_str().cmp(primary_role_id))
        .is_ok()
}

/// Advances the single workspace access generation, synchronizes every member
/// projection, and revokes active sessions in the same transaction. Cards are
/// reissued lazily during the next authenticated connection.
pub(crate) fn advance_policy_generation(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    expected_generation: u64,
    updated_at_unix_ms: u64,
) -> Result<Option<u64>, postgres::Error> {
    let expected = i64::try_from(expected_generation).unwrap_or(i64::MAX);
    let updated_at = i64::try_from(updated_at_unix_ms).unwrap_or(i64::MAX);
    let row = transaction.query_opt(
        "UPDATE yichen_server.policy_state
         SET policy_generation = policy_generation + 1, updated_at_unix_ms = $3
         WHERE workspace_id = $1 AND policy_generation = $2
           AND policy_generation < 9223372036854775807
         RETURNING policy_generation",
        &[&workspace_id, &expected, &updated_at],
    )?;
    let Some(row) = row else {
        return Ok(None);
    };
    let next = row.get::<_, i64>(0);
    transaction.execute(
        "UPDATE yichen_server.members
         SET policy_generation = $2,
             updated_at_unix_ms = GREATEST(updated_at_unix_ms, $3)
         WHERE workspace_id = $1",
        &[&workspace_id, &next, &updated_at],
    )?;
    transaction.execute(
        "UPDATE yichen_server.short_sessions SET state = 'revoked'
         WHERE workspace_id = $1 AND state = 'active'",
        &[&workspace_id],
    )?;
    Ok(u64::try_from(next).ok())
}

#[cfg(test)]
mod tests {
    use super::role_is_allowed;

    #[test]
    fn content_authorization_uses_only_the_exact_primary_role() {
        let allowed = vec![
            "administrator".to_owned(),
            "core_administrator".to_owned(),
            "custom_reviewer".to_owned(),
            "member".to_owned(),
        ];
        for role in [
            "administrator",
            "core_administrator",
            "custom_reviewer",
            "member",
        ] {
            assert!(role_is_allowed(role, &allowed));
        }
        assert!(!role_is_allowed("all_members", &allowed));
        assert!(!role_is_allowed("custom_writer", &allowed));
    }
}
