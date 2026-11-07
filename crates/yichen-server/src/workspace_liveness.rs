use std::collections::BTreeSet;

use postgres::GenericClient;

pub const WORKSPACE_DISCONNECT_GRACE_MS: u64 = 20 * 60 * 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceLivenessError {
    InvalidInput,
    DatabaseUnavailable,
}

pub fn workspace_connected_member_ids<C: GenericClient>(
    client: &mut C,
    workspace_id: &str,
    now_unix_ms: u64,
) -> Result<BTreeSet<String>, WorkspaceLivenessError> {
    let now = i64::try_from(now_unix_ms).map_err(|_| WorkspaceLivenessError::InvalidInput)?;
    read_connected_members(client, workspace_id, Some(now))
}

pub(crate) fn workspace_connected_member_ids_snapshot<C: GenericClient>(
    client: &mut C,
    workspace_id: &str,
) -> Result<BTreeSet<String>, WorkspaceLivenessError> {
    read_connected_members(client, workspace_id, None)
}

fn read_connected_members<C: GenericClient>(
    client: &mut C,
    workspace_id: &str,
    controlled_now: Option<i64>,
) -> Result<BTreeSet<String>, WorkspaceLivenessError> {
    if workspace_id.len() != 32
        || !workspace_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || controlled_now.is_some_and(|now| now <= 0)
    {
        return Err(WorkspaceLivenessError::InvalidInput);
    }
    let grace = WORKSPACE_DISCONNECT_GRACE_MS as i64;
    // Executor-time sampling happens after the statement snapshot is established.
    // Materialization makes both bounds use one clock, not the earlier request time.
    let rows = client
        .query(
            "WITH observed_clock AS MATERIALIZED (
                 SELECT COALESCE($2::bigint,
                     FLOOR(EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint) AS now_unix_ms
             )
             SELECT DISTINCT i.member_id
             FROM yichen_server.member_device_interactions i
             CROSS JOIN observed_clock clock
             JOIN yichen_server.members m
               ON m.workspace_id = i.workspace_id AND m.member_id = i.member_id
             JOIN yichen_server.member_devices d
               ON d.workspace_id = i.workspace_id
              AND d.member_id = i.member_id AND d.device_id = i.device_id
             WHERE i.workspace_id = $1 AND m.status = 'active'
               AND d.status = 'allowed' AND d.revoked_at_unix_ms IS NULL
               AND clock.now_unix_ms > 0
               AND i.last_successful_interaction_at_unix_ms >= GREATEST(clock.now_unix_ms - $3, 0)
               AND i.last_successful_interaction_at_unix_ms <= clock.now_unix_ms
             ORDER BY i.member_id",
            &[&workspace_id, &controlled_now, &grace],
        )
        .map_err(|_| WorkspaceLivenessError::DatabaseUnavailable)?;
    Ok(rows.into_iter().map(|row| row.get(0)).collect())
}

pub const fn workspace_connection_is_live(last_success_unix_ms: u64, now_unix_ms: u64) -> bool {
    last_success_unix_ms > 0
        && now_unix_ms >= last_success_unix_ms
        && now_unix_ms - last_success_unix_ms <= WORKSPACE_DISCONNECT_GRACE_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_liveness_uses_server_time_and_twenty_minute_disconnect_grace() {
        let last = 2_000_000;
        assert!(workspace_connection_is_live(
            last,
            last + 19 * 60 * 1_000 + 59_999
        ));
        assert!(workspace_connection_is_live(
            last,
            last + WORKSPACE_DISCONNECT_GRACE_MS
        ));
        assert!(!workspace_connection_is_live(
            last,
            last + WORKSPACE_DISCONNECT_GRACE_MS + 1
        ));
        assert!(!workspace_connection_is_live(0, last));
        assert!(!workspace_connection_is_live(last + 1, last));
    }

    #[test]
    fn another_live_device_keeps_the_member_connected_without_view_activity() {
        let now = 3_000_000;
        let device_successes = [now - WORKSPACE_DISCONNECT_GRACE_MS - 1, now - 60_000];
        assert!(
            device_successes
                .into_iter()
                .any(|last| workspace_connection_is_live(last, now))
        );
        assert!(
            ![now - WORKSPACE_DISCONNECT_GRACE_MS - 1]
                .into_iter()
                .any(|last| workspace_connection_is_live(last, now))
        );
    }
}
