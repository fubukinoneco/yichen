//! Durable cancellation handoff for Workbench runs owned by resource indexing.
//!
//! Session state is authoritative. The outbox exists so revoking that state and
//! requesting the external cancellation cannot be separated by a process crash.

use std::fmt;

use postgres::GenericClient;

use crate::storage::PostgresResourceIdentityStore;

pub const WORKBENCH_CANCEL_CLAIM_LIMIT_MAX: u16 = 64;
pub const WORKBENCH_CANCEL_LEASE_MS: u64 = 30_000;
pub const WORKBENCH_CANCEL_RETRY_BASE_MS: u64 = 1_000;
pub const WORKBENCH_CANCEL_RETRY_MAX_MS: u64 = 30_000;
/// External cancellation is best-effort.  Keep retrying long enough to cover
/// the managed sidecar dispatch grace, then leave a terminal diagnostic rather
/// than blocking the local resource task forever.
pub const WORKBENCH_CANCEL_MAX_ATTEMPTS: u64 = 13;
/// The managed-sidecar request boundary is 180 seconds. Keep a cushion so a
/// cancellation that races an in-flight submit cannot conclude "not found"
/// before that submit has either returned or timed out.
pub const WORKBENCH_CANCEL_NOT_FOUND_GRACE_MS: u64 = 240_000;
pub const WORKBENCH_CANCEL_COMPLETED_RETENTION_MS: u64 = 86_400_000;

pub const RESOURCE_WORKBENCH_CANCEL_OUTBOX_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_resource.resource_workbench_cancel_outbox (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    target_kind text NOT NULL CHECK (target_kind IN ('run', 'stage3_session')),
    target_id text NOT NULL CHECK (length(target_id) BETWEEN 1 AND 128),
    reason_code text NOT NULL CHECK (length(reason_code) BETWEEN 1 AND 128),
    status text NOT NULL CHECK (status IN ('pending', 'leased', 'completed')),
    enqueue_generation bigint NOT NULL CHECK (enqueue_generation > 0),
    attempt_count bigint NOT NULL CHECK (attempt_count >= 0),
    next_attempt_at_unix_ms bigint NOT NULL CHECK (next_attempt_at_unix_ms > 0),
    not_found_grace_until_unix_ms bigint NOT NULL
        CHECK (not_found_grace_until_unix_ms > 0),
    lease_token text CHECK (lease_token IS NULL OR length(lease_token) BETWEEN 1 AND 128),
    lease_expires_at_unix_ms bigint
        CHECK (lease_expires_at_unix_ms IS NULL OR lease_expires_at_unix_ms > 0),
    last_error_code text CHECK (
        last_error_code IS NULL OR length(last_error_code) BETWEEN 1 AND 128
    ),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    completed_at_unix_ms bigint CHECK (
        completed_at_unix_ms IS NULL OR completed_at_unix_ms >= created_at_unix_ms
    ),
    PRIMARY KEY (owner_id, target_kind, target_id),
    CHECK (
        (status = 'leased' AND lease_token IS NOT NULL AND lease_expires_at_unix_ms IS NOT NULL)
        OR (status <> 'leased' AND lease_token IS NULL AND lease_expires_at_unix_ms IS NULL)
    ),
    CHECK ((status = 'completed') = (completed_at_unix_ms IS NOT NULL))
);

CREATE INDEX IF NOT EXISTS resource_workbench_cancel_outbox_due
ON yichen_resource.resource_workbench_cancel_outbox(
    status, next_attempt_at_unix_ms, created_at_unix_ms, owner_id, target_kind, target_id
);

-- Every enqueue is a new authority-revocation observation. Incrementing the
-- generation invalidates a worker that claimed an older observation and also
-- reactivates a completed/not-found tombstone after a late submit returns.
CREATE OR REPLACE FUNCTION yichen_resource.enqueue_resource_workbench_cancel(
    p_owner_id text,
    p_target_kind text,
    p_target_id text,
    p_reason_code text,
    p_now_unix_ms bigint
) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO yichen_resource.resource_workbench_cancel_outbox(
        owner_id, target_kind, target_id, reason_code, status,
        enqueue_generation, attempt_count, next_attempt_at_unix_ms,
        not_found_grace_until_unix_ms, lease_token, lease_expires_at_unix_ms,
        last_error_code, created_at_unix_ms, updated_at_unix_ms,
        completed_at_unix_ms
    ) VALUES (
        p_owner_id, p_target_kind, p_target_id, p_reason_code, 'pending',
        1, 0, p_now_unix_ms,
        p_now_unix_ms + 240000, NULL, NULL, NULL,
        p_now_unix_ms, p_now_unix_ms, NULL
    )
    ON CONFLICT (owner_id, target_kind, target_id) DO UPDATE SET
        reason_code = EXCLUDED.reason_code,
        status = 'pending',
        enqueue_generation =
            yichen_resource.resource_workbench_cancel_outbox.enqueue_generation + 1,
        attempt_count = 0,
        next_attempt_at_unix_ms = EXCLUDED.next_attempt_at_unix_ms,
        not_found_grace_until_unix_ms = EXCLUDED.not_found_grace_until_unix_ms,
        lease_token = NULL,
        lease_expires_at_unix_ms = NULL,
        last_error_code = NULL,
        updated_at_unix_ms = EXCLUDED.updated_at_unix_ms,
        completed_at_unix_ms = NULL;
END;
$$;

CREATE OR REPLACE FUNCTION yichen_resource.enqueue_stage2_workbench_cancellation()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM yichen_resource.enqueue_resource_workbench_cancel(
        NEW.owner_id,
        'run',
        node.value->>'writer_run_id',
        CASE NEW.state
            WHEN 'cancelling' THEN 'resource.stage2.session_cancelling'
            ELSE 'resource.stage2.session_frozen'
        END,
        GREATEST(NEW.updated_at_unix_ms, 1)
    )
    FROM jsonb_array_elements(
        CASE
            WHEN jsonb_typeof(NEW.nodes) = 'array' THEN NEW.nodes
            ELSE '[]'::jsonb
        END
    ) AS node(value)
    WHERE COALESCE(node.value->>'writer_run_id', '') <> '';
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS resource_stage2_enqueue_workbench_cancellation
ON yichen_resource.resource_stage2_sessions;
CREATE TRIGGER resource_stage2_enqueue_workbench_cancellation
AFTER UPDATE OF state ON yichen_resource.resource_stage2_sessions
FOR EACH ROW
WHEN (
    OLD.state IS DISTINCT FROM NEW.state
    AND NEW.state IN ('cancelling', 'frozen')
)
EXECUTE FUNCTION yichen_resource.enqueue_stage2_workbench_cancellation();

CREATE OR REPLACE FUNCTION yichen_resource.enqueue_stage3_workbench_cancellation()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM yichen_resource.enqueue_resource_workbench_cancel(
        NEW.owner_id,
        'stage3_session',
        NEW.session_id,
        'resource.stage3.session_' || NEW.state,
        GREATEST(NEW.updated_at_unix_ms, 1)
    );
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS resource_stage3_enqueue_workbench_cancellation
ON yichen_resource.resource_stage3_sessions;
CREATE TRIGGER resource_stage3_enqueue_workbench_cancellation
AFTER UPDATE OF state ON yichen_resource.resource_stage3_sessions
FOR EACH ROW
WHEN (
    OLD.state IS DISTINCT FROM NEW.state
    AND NEW.state IN ('cancelled', 'failed', 'stale')
)
EXECUTE FUNCTION yichen_resource.enqueue_stage3_workbench_cancellation();
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkbenchCancelTargetKind {
    Run,
    Stage3Session,
}

impl WorkbenchCancelTargetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Stage3Session => "stage3_session",
        }
    }

    fn parse(value: &str) -> Result<Self, WorkbenchCancelOutboxError> {
        match value {
            "run" => Ok(Self::Run),
            "stage3_session" => Ok(Self::Stage3Session),
            _ => Err(outbox_error(WorkbenchCancelOutboxErrorKind::Integrity)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkbenchCancelEnqueueRequest {
    pub owner_id: String,
    pub target_kind: WorkbenchCancelTargetKind,
    pub target_id: String,
    pub reason_code: String,
    pub now_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkbenchCancelClaim {
    pub owner_id: String,
    pub target_kind: WorkbenchCancelTargetKind,
    pub target_id: String,
    pub reason_code: String,
    pub enqueue_generation: u64,
    pub attempt_count: u64,
    pub not_found_grace_until_unix_ms: u64,
    pub lease_token: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkbenchCancelOutboxErrorKind {
    InvalidInput,
    Conflict,
    Integrity,
    StorageUnavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkbenchCancelOutboxError {
    kind: WorkbenchCancelOutboxErrorKind,
}

impl WorkbenchCancelOutboxError {
    pub const fn kind(&self) -> WorkbenchCancelOutboxErrorKind {
        self.kind
    }
}

impl fmt::Display for WorkbenchCancelOutboxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "resource Workbench cancellation outbox error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for WorkbenchCancelOutboxError {}

fn outbox_error(kind: WorkbenchCancelOutboxErrorKind) -> WorkbenchCancelOutboxError {
    WorkbenchCancelOutboxError { kind }
}

fn validate_identifier(value: &str) -> Result<(), WorkbenchCancelOutboxError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
    {
        return Err(outbox_error(WorkbenchCancelOutboxErrorKind::InvalidInput));
    }
    Ok(())
}

fn to_i64(value: u64) -> Result<i64, WorkbenchCancelOutboxError> {
    i64::try_from(value).map_err(|_| outbox_error(WorkbenchCancelOutboxErrorKind::InvalidInput))
}

fn from_i64(value: i64) -> Result<u64, WorkbenchCancelOutboxError> {
    u64::try_from(value).map_err(|_| outbox_error(WorkbenchCancelOutboxErrorKind::Integrity))
}

pub fn workbench_cancel_retry_delay_ms(attempt_count: u64) -> u64 {
    let shift = attempt_count.saturating_sub(1).min(5) as u32;
    WORKBENCH_CANCEL_RETRY_BASE_MS
        .saturating_mul(1_u64 << shift)
        .min(WORKBENCH_CANCEL_RETRY_MAX_MS)
}

fn workbench_cancel_next_attempt_at_unix_ms(now_unix_ms: u64, attempt_count: u64) -> u64 {
    now_unix_ms
        .saturating_add(workbench_cancel_retry_delay_ms(attempt_count))
        .max(1)
}

pub(crate) fn enqueue_workbench_cancel_in_transaction<C: GenericClient>(
    client: &mut C,
    request: &WorkbenchCancelEnqueueRequest,
) -> Result<(), WorkbenchCancelOutboxError> {
    validate_identifier(&request.owner_id)?;
    validate_identifier(&request.target_id)?;
    validate_identifier(&request.reason_code)?;
    if request.now_unix_ms == 0 {
        return Err(outbox_error(WorkbenchCancelOutboxErrorKind::InvalidInput));
    }
    client
        .query_one(
            "SELECT yichen_resource.enqueue_resource_workbench_cancel($1, $2, $3, $4, $5)",
            &[
                &request.owner_id,
                &request.target_kind.as_str(),
                &request.target_id,
                &request.reason_code,
                &to_i64(request.now_unix_ms)?,
            ],
        )
        .map_err(|_| outbox_error(WorkbenchCancelOutboxErrorKind::StorageUnavailable))?;
    Ok(())
}

impl PostgresResourceIdentityStore {
    pub fn enqueue_workbench_cancel(
        &self,
        request: &WorkbenchCancelEnqueueRequest,
    ) -> Result<(), WorkbenchCancelOutboxError> {
        let mut client = self
            .client()
            .map_err(|_| outbox_error(WorkbenchCancelOutboxErrorKind::StorageUnavailable))?;
        enqueue_workbench_cancel_in_transaction(&mut **client, request)
    }

    pub fn claim_due_workbench_cancels(
        &self,
        owner_id: &str,
        lease_token: &str,
        now_unix_ms: u64,
        limit: u16,
    ) -> Result<Vec<WorkbenchCancelClaim>, WorkbenchCancelOutboxError> {
        validate_identifier(owner_id)?;
        validate_identifier(lease_token)?;
        if now_unix_ms == 0 || limit == 0 || limit > WORKBENCH_CANCEL_CLAIM_LIMIT_MAX {
            return Err(outbox_error(WorkbenchCancelOutboxErrorKind::InvalidInput));
        }
        let now = to_i64(now_unix_ms)?;
        let lease_expires = to_i64(now_unix_ms.saturating_add(WORKBENCH_CANCEL_LEASE_MS))?;
        let mut client = self
            .client()
            .map_err(|_| outbox_error(WorkbenchCancelOutboxErrorKind::StorageUnavailable))?;
        let rows = client
            .query(
                "WITH due AS (
                    SELECT owner_id, target_kind, target_id
                    FROM yichen_resource.resource_workbench_cancel_outbox
                    WHERE owner_id = $1
                      AND status <> 'completed'
                      AND next_attempt_at_unix_ms <= $3
                      AND (status = 'pending' OR lease_expires_at_unix_ms <= $3)
                    ORDER BY next_attempt_at_unix_ms, created_at_unix_ms,
                             target_kind, target_id
                    FOR UPDATE SKIP LOCKED
                    LIMIT $4
                 )
                 UPDATE yichen_resource.resource_workbench_cancel_outbox o
                 SET status = 'leased', lease_token = $2,
                     lease_expires_at_unix_ms = $5, updated_at_unix_ms = $3
                 FROM due
                 WHERE o.owner_id = due.owner_id
                   AND o.target_kind = due.target_kind
                   AND o.target_id = due.target_id
                 RETURNING o.owner_id, o.target_kind, o.target_id, o.reason_code,
                           o.enqueue_generation, o.attempt_count,
                           o.not_found_grace_until_unix_ms, o.lease_token",
                &[
                    &owner_id,
                    &lease_token,
                    &now,
                    &i64::from(limit),
                    &lease_expires,
                ],
            )
            .map_err(|_| outbox_error(WorkbenchCancelOutboxErrorKind::StorageUnavailable))?;
        rows.into_iter()
            .map(|row| {
                Ok(WorkbenchCancelClaim {
                    owner_id: row.get("owner_id"),
                    target_kind: WorkbenchCancelTargetKind::parse(
                        row.get::<_, String>("target_kind").as_str(),
                    )?,
                    target_id: row.get("target_id"),
                    reason_code: row.get("reason_code"),
                    enqueue_generation: from_i64(row.get("enqueue_generation"))?,
                    attempt_count: from_i64(row.get("attempt_count"))?,
                    not_found_grace_until_unix_ms: from_i64(
                        row.get("not_found_grace_until_unix_ms"),
                    )?,
                    lease_token: row.get("lease_token"),
                })
            })
            .collect()
    }

    pub fn complete_workbench_cancel(
        &self,
        claim: &WorkbenchCancelClaim,
        now_unix_ms: u64,
    ) -> Result<(), WorkbenchCancelOutboxError> {
        if now_unix_ms == 0 {
            return Err(outbox_error(WorkbenchCancelOutboxErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| outbox_error(WorkbenchCancelOutboxErrorKind::StorageUnavailable))?;
        let updated = client
            .execute(
                "UPDATE yichen_resource.resource_workbench_cancel_outbox
                 SET status = 'completed', lease_token = NULL,
                     lease_expires_at_unix_ms = NULL, last_error_code = NULL,
                     completed_at_unix_ms = $6, updated_at_unix_ms = $6
                 WHERE owner_id = $1 AND target_kind = $2 AND target_id = $3
                   AND enqueue_generation = $4 AND status = 'leased'
                   AND lease_token = $5",
                &[
                    &claim.owner_id,
                    &claim.target_kind.as_str(),
                    &claim.target_id,
                    &to_i64(claim.enqueue_generation)?,
                    &claim.lease_token,
                    &to_i64(now_unix_ms)?,
                ],
            )
            .map_err(|_| outbox_error(WorkbenchCancelOutboxErrorKind::StorageUnavailable))?;
        if updated != 1 {
            return Err(outbox_error(WorkbenchCancelOutboxErrorKind::Conflict));
        }
        Ok(())
    }

    pub fn retry_workbench_cancel(
        &self,
        claim: &WorkbenchCancelClaim,
        error_code: &str,
        now_unix_ms: u64,
    ) -> Result<(), WorkbenchCancelOutboxError> {
        validate_identifier(error_code)?;
        if now_unix_ms == 0 {
            return Err(outbox_error(WorkbenchCancelOutboxErrorKind::InvalidInput));
        }
        let next_attempt_count = claim.attempt_count.saturating_add(1);
        let next_attempt_at =
            workbench_cancel_next_attempt_at_unix_ms(now_unix_ms, next_attempt_count);
        let mut client = self
            .client()
            .map_err(|_| outbox_error(WorkbenchCancelOutboxErrorKind::StorageUnavailable))?;
        let updated = client
            .execute(
                "UPDATE yichen_resource.resource_workbench_cancel_outbox
                 SET status = CASE WHEN $6 >= $10 THEN 'completed' ELSE 'pending' END,
                     attempt_count = $6,
                     next_attempt_at_unix_ms = CASE WHEN $6 >= $10 THEN $9 ELSE $7 END,
                     lease_token = NULL,
                     lease_expires_at_unix_ms = NULL, last_error_code = $8,
                     completed_at_unix_ms = CASE WHEN $6 >= $10 THEN $9 ELSE NULL END,
                     updated_at_unix_ms = $9
                 WHERE owner_id = $1 AND target_kind = $2 AND target_id = $3
                   AND enqueue_generation = $4 AND status = 'leased'
                   AND lease_token = $5",
                &[
                    &claim.owner_id,
                    &claim.target_kind.as_str(),
                    &claim.target_id,
                    &to_i64(claim.enqueue_generation)?,
                    &claim.lease_token,
                    &to_i64(next_attempt_count)?,
                    &to_i64(next_attempt_at)?,
                    &error_code,
                    &to_i64(now_unix_ms)?,
                    &to_i64(WORKBENCH_CANCEL_MAX_ATTEMPTS)?,
                ],
            )
            .map_err(|_| outbox_error(WorkbenchCancelOutboxErrorKind::StorageUnavailable))?;
        if updated != 1 {
            return Err(outbox_error(WorkbenchCancelOutboxErrorKind::Conflict));
        }
        Ok(())
    }

    pub fn compact_completed_workbench_cancels(
        &self,
        owner_id: &str,
        completed_before_unix_ms: u64,
        limit: u16,
    ) -> Result<u64, WorkbenchCancelOutboxError> {
        validate_identifier(owner_id)?;
        if completed_before_unix_ms == 0 || limit == 0 || limit > WORKBENCH_CANCEL_CLAIM_LIMIT_MAX {
            return Err(outbox_error(WorkbenchCancelOutboxErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| outbox_error(WorkbenchCancelOutboxErrorKind::StorageUnavailable))?;
        client
            .execute(
                "WITH expired AS (
                    SELECT owner_id, target_kind, target_id
                    FROM yichen_resource.resource_workbench_cancel_outbox
                    WHERE owner_id = $1 AND status = 'completed'
                      AND completed_at_unix_ms <= $2
                    ORDER BY completed_at_unix_ms, target_kind, target_id
                    FOR UPDATE SKIP LOCKED
                    LIMIT $3
                 )
                 DELETE FROM yichen_resource.resource_workbench_cancel_outbox o
                 USING expired
                 WHERE o.owner_id = expired.owner_id
                   AND o.target_kind = expired.target_kind
                   AND o.target_id = expired.target_id",
                &[
                    &owner_id,
                    &to_i64(completed_before_unix_ms)?,
                    &i64::from(limit),
                ],
            )
            .map_err(|_| outbox_error(WorkbenchCancelOutboxErrorKind::StorageUnavailable))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_backoff_is_exponential_and_bounded() {
        assert_eq!(workbench_cancel_retry_delay_ms(1), 1_000);
        assert_eq!(workbench_cancel_retry_delay_ms(2), 2_000);
        assert_eq!(workbench_cancel_retry_delay_ms(6), 30_000);
        assert_eq!(workbench_cancel_retry_delay_ms(u64::MAX), 30_000);
    }

    #[test]
    fn migration_owns_one_shared_queue_and_generation_fenced_reactivation() {
        for required in [
            "resource_workbench_cancel_outbox",
            "PRIMARY KEY (owner_id, target_kind, target_id)",
            "enqueue_generation =",
            "enqueue_generation + 1",
            "status = 'pending'",
            "completed_at_unix_ms = NULL",
        ] {
            assert!(RESOURCE_WORKBENCH_CANCEL_OUTBOX_MIGRATION_SQL.contains(required));
        }
        assert!(
            RESOURCE_WORKBENCH_CANCEL_OUTBOX_MIGRATION_SQL
                .contains("NEW.state IN ('cancelling', 'frozen')")
        );
        assert!(
            RESOURCE_WORKBENCH_CANCEL_OUTBOX_MIGRATION_SQL
                .contains("NEW.state IN ('cancelled', 'failed', 'stale')")
        );
    }

    #[test]
    fn not_found_grace_exceeds_the_managed_sidecar_request_window() {
        const { assert!(WORKBENCH_CANCEL_NOT_FOUND_GRACE_MS > 180_000) };
        const { assert!(WORKBENCH_CANCEL_COMPLETED_RETENTION_MS > WORKBENCH_CANCEL_NOT_FOUND_GRACE_MS) };
        assert!(RESOURCE_WORKBENCH_CANCEL_OUTBOX_MIGRATION_SQL.contains("+ 240000"));
    }

    #[test]
    fn ordinary_failure_keeps_retrying_after_not_found_grace_elapsed() {
        let grace_until = WORKBENCH_CANCEL_NOT_FOUND_GRACE_MS;
        let now = grace_until.saturating_add(1);
        let next = workbench_cancel_next_attempt_at_unix_ms(now, 100);
        assert!(next > now);
        assert_eq!(next - now, WORKBENCH_CANCEL_RETRY_MAX_MS);
        assert!(
            !RESOURCE_WORKBENCH_CANCEL_OUTBOX_MIGRATION_SQL
                .contains("not_found_grace_until_unix_ms >= next_attempt_at_unix_ms")
        );
    }

    #[test]
    fn retry_limit_is_terminal_but_keeps_the_last_external_error() {
        assert_eq!(WORKBENCH_CANCEL_MAX_ATTEMPTS, 13);
        let source = include_str!("workbench_cancel_outbox.rs");
        assert!(source.contains("CASE WHEN $6 >= $10 THEN 'completed' ELSE 'pending' END"));
        assert!(source.contains("last_error_code = $8"));
        assert!(
            source.contains("completed_at_unix_ms = CASE WHEN $6 >= $10 THEN $9 ELSE NULL END")
        );
    }
}
