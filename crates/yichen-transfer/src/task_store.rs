//! Host-owned canonical journal. Callers must resolve current authority before
//! using these private host ports; serialized actors/tickets are never grants.
use postgres::{GenericClient, Row};
use serde::{Deserialize, Serialize};
use yichen_contracts::{
    AuthenticatedTransferContext, TransferActor, TransferCommitReceipt,
    TransferReceivedStreamClaims, TransferReceiverCommitAcceptance, TransferReceiverIntent,
    TransferResumeState, UnifiedTransferDescriptor, UnifiedTransferIdentity, UnifiedTransferState,
    VerifiedTransferChunk, validate_transfer_sha256,
};

use super::storage::PostgresTransferStore;
use crate::core::{CoreError, TransferSessionProgress};
use crate::integrity::sha256;

#[path = "task_store/verified_ranges.rs"]
mod verified_ranges;
#[path = "task_store/lifecycle.rs"]
mod lifecycle;
#[path = "task_store/intake.rs"]
mod intake;
pub use intake::{CanonicalTransferIntake, CanonicalTransferPreparation};
#[path = "task_store/purpose.rs"]
mod purpose;
pub use purpose::{CanonicalTransferPurpose, ComponentAssetBinding, ComponentUserDataBinding,
    CANONICAL_TRANSFER_PURPOSE_MAX_BYTES};
pub use lifecycle::{CanonicalTransferTerminalReason, DISCONNECTION_RETENTION_MS};
#[path = "task_store/userdata_finalization.rs"]
mod userdata_finalization;
#[path = "task_store/owner_private.rs"]
mod owner_private;
pub use userdata_finalization::{ClaimedUserDataFinalization, ComponentUserDataFinalization,
    ComponentUserDataFinalizationIntent, ComponentUserDataFinalizationPhase,
    UserDataFinalizationClaimOutcome};
#[cfg(test)]
pub(super) use lifecycle::interruption_after_progress;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskVisibility {
    Private,
    Shared,
}

impl TaskVisibility {
    fn database_value(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Shared => "shared",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalTransferTask {
    pub descriptor: UnifiedTransferDescriptor,
    pub actor: TransferActor,
    pub request_sha256: String,
    pub purpose: Option<CanonicalTransferPurpose>,
    pub receiver_intent: Option<TransferReceiverIntent>,
    pub receiver_acceptance: Option<TransferReceiverCommitAcceptance>,
    pub staging_id: String,
    pub expires_at_unix_ms: u64,
    pub progress: TransferSessionProgress,
    pub visibility: TaskVisibility,
    pub display_name: Option<String>,
    pub accepted_sequence: u64,
    pub revision: u64,
    /// Transport observation, not receiver verification or completion.
    pub sent_bytes: u64,
    pub receipt: Option<TransferCommitReceipt>,
    /// Business publication evidence, distinct from the transfer-stage receipt.
    pub userdata_finalization: Option<ComponentUserDataFinalization>,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    pub disconnected_at_unix_ms: Option<u64>,
    pub terminal_reason: Option<CanonicalTransferTerminalReason>,
    pub cache_retired_at_unix_ms: Option<u64>,
    pub last_activity_at_unix_ms: u64,
}

impl CanonicalTransferTask {
    pub fn interruption_expired_at(&self, now: u64) -> bool { lifecycle::due(self, now) }

    pub fn conversation_media_staging_retirement_eligible(&self)->bool{
        if !matches!(self.purpose,Some(CanonicalTransferPurpose::ConversationMedia(_))){return false;}
        if self.progress.state==UnifiedTransferState::Completed {
            return self.receipt.as_ref().is_some_and(|receipt|receipt.status==yichen_contracts::TransferCommitStatus::Committed
                &&receipt.identity==self.descriptor.identity&&receipt.actor==self.actor&&receipt.object==self.descriptor.sink
                &&receipt.size_bytes==self.descriptor.total_bytes
                &&self.descriptor.expected_sha256.as_deref()==Some(receipt.sha256.as_str()));
        }
        matches!(self.progress.state,UnifiedTransferState::Failed|UnifiedTransferState::Cancelled|UnifiedTransferState::Revoked)
            &&self.receiver_acceptance.is_none()&&self.receipt.is_none()
    }

    /// This bounded construction is used once during restoration, never on the
    /// hot chunk path or while projecting a queue/task status.
    pub(super) fn resume_state(
        &self,
        chunks: Vec<VerifiedTransferChunk>,
    ) -> Result<TransferResumeState, CoreError> {
        if chunks.len() != self.progress.verified_chunk_count as usize
            || chunks
                .iter()
                .map(|chunk| u64::from(chunk.length))
                .sum::<u64>()
                != self.progress.verified_bytes
        {
            return Err(CoreError::Conflict);
        }
        let checkpoint = TransferResumeState {
            descriptor: self.descriptor.clone(),
            actor: self.actor.clone(),
            staging_id: self.staging_id.clone(),
            state: self.progress.state,
            verified_chunks: chunks,
            verified_sha256: self.progress.verified_sha256.clone(),
            expires_at_unix_ms: self.expires_at_unix_ms,
        };
        checkpoint
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        Ok(checkpoint)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskTicketGrant {
    pub ticket_id: String,
    pub context: AuthenticatedTransferContext,
    pub task: CanonicalTransferTask,
    pub expires_at_unix_ms: u64,
}

/// A dedicated connection owns the canonical worker slot across processes.
/// Losing the connection releases the slot; the durable commit CAS remains
/// authoritative and must still be re-read before any recovered effect.
pub struct CanonicalTransferWorkerLease {
    client: postgres::Client,
    key: i64,
}
impl CanonicalTransferWorkerLease {
    pub fn try_acquire(mut client: postgres::Client, identity: &UnifiedTransferIdentity)
        -> Result<Option<Self>, CoreError> {
        identity.validate().map_err(|_| CoreError::InvalidContract)?;
        let digest = sha256(&serde_json::to_vec(&("yichen.transfer.worker.v1", identity)).map_err(|_| CoreError::InvalidContract)?);
        let key = i64::from_str_radix(&digest[..15], 16).map_err(|_| CoreError::InvalidContract)?;
        let acquired: bool = client.query_one("SELECT pg_try_advisory_lock($1)", &[&key])
            .map_err(storage_error)?.get(0);
        Ok(acquired.then_some(Self { client, key }))
    }
    pub fn check_connection(&mut self) -> Result<(), CoreError> {
        self.client.simple_query("SELECT 1").map_err(|_| CoreError::EffectUncertain)?;
        Ok(())
    }
}
impl Drop for CanonicalTransferWorkerLease {
    fn drop(&mut self) {
        let _ = self.client.query_one("SELECT pg_advisory_unlock($1)", &[&self.key]);
    }
}

impl PostgresTransferStore {
    /// Idempotent only for the exact original host binding. No checkpoint from
    /// a legacy offset is promoted here; creation always starts without proof.
    pub fn create_canonical_task(
        &self,
        checkpoint: &TransferResumeState,
        context: &AuthenticatedTransferContext,
        request_sha256: &str,
        receiver_intent: Option<&TransferReceiverIntent>,
        visibility: TaskVisibility,
        display_name: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<CanonicalTransferTask, CoreError> {
        self.create_canonical_task_with_purpose(checkpoint, context, request_sha256,
            receiver_intent, None, visibility, display_name, now_unix_ms)
    }

    pub fn create_canonical_task_with_purpose(
        &self,
        checkpoint: &TransferResumeState,
        context: &AuthenticatedTransferContext,
        request_sha256: &str,
        receiver_intent: Option<&TransferReceiverIntent>,
        purpose: Option<&CanonicalTransferPurpose>,
        visibility: TaskVisibility,
        display_name: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<CanonicalTransferTask, CoreError> {
        checkpoint
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        validate_transfer_sha256(request_sha256).map_err(|_| CoreError::InvalidContract)?;
        if let Some(purpose) = purpose { purpose.validate_task(&checkpoint.descriptor, &checkpoint.actor)?; }
        if matches!(&checkpoint.actor, TransferActor::TrustedDevice { .. })
            && !matches!(purpose, Some(CanonicalTransferPurpose::PersonalAppearance(_)|CanonicalTransferPurpose::ConversationMedia(_))) {
            return Err(CoreError::AuthorizationDenied);
        }
        if let Some(intent) = receiver_intent {
            intent.validate().map_err(|_| CoreError::InvalidContract)?;
            if checkpoint.descriptor.direction != yichen_contracts::TransferDirection::Download
                || checkpoint.descriptor.sink != intent.destination
                || !match &checkpoint.actor {
                    TransferActor::ServerMember { device_id, .. } => device_id == &intent.device_id,
                    TransferActor::TrustedDevice { device_id, .. } => device_id == &intent.device_id
                        && matches!(purpose, Some(CanonicalTransferPurpose::PersonalAppearance(_)|CanonicalTransferPurpose::ConversationMedia(_))),
                    TransferActor::LocalCaller { .. } => false,
                }
            {
                return Err(CoreError::Conflict);
            }
        }
        if checkpoint.actor != context.actor
            || checkpoint.descriptor.identity.source_id != context.source_id
        {
            return Err(CoreError::Conflict);
        }
        if checkpoint.state != UnifiedTransferState::Queued
            || !checkpoint.verified_chunks.is_empty()
            || checkpoint.verified_sha256.is_some()
            || now_unix_ms >= checkpoint.expires_at_unix_ms
            || display_name.is_some_and(|name| {
                name.is_empty() || name.len() > 1024 || name.chars().any(char::is_control)
            })
        {
            return Err(CoreError::InvalidContract);
        }
        let descriptor = json(&checkpoint.descriptor)?;
        let actor = json(&checkpoint.actor)?;
        if checkpoint
            .descriptor
            .total_bytes
            .div_ceil(u64::from(checkpoint.descriptor.chunk_bytes))
            > 65_536
        {
            return Err(CoreError::LimitExceeded);
        }
        let progress = json(&TransferSessionProgress {
            state: checkpoint.state,
            verified_bytes: 0,
            verified_chunk_count: 0,
            verified_sha256: None,
        })?;
        let expires = database_u64(checkpoint.expires_at_unix_ms)?;
        let receiver = receiver_intent.map(json).transpose()?;
        let purpose_json = purpose.map(json).transpose()?;
        let now = database_u64(now_unix_ms)?;
        let identity = &checkpoint.descriptor.identity;
        let mut client = self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        intake::ensure_claim(&mut tx, identity, &checkpoint.actor, request_sha256, purpose)?;
        if let Some(purpose) = purpose {
            intake::check_prepared_task(&mut tx, checkpoint, request_sha256, purpose)?;
        }
        tx.execute(
            "INSERT INTO yichen_transfer.canonical_tasks
             (source_id, transfer_id, idempotency_key, descriptor_json, actor_json,
              staging_id, expires_at_unix_ms, progress_json, visibility, display_name, revision,
              request_sha256,
              receiver_intent_json, purpose_json,
              created_at_unix_ms, updated_at_unix_ms,last_activity_at_unix_ms)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,1,$11,$12,$14,$13,$13,$13)
             ON CONFLICT DO NOTHING",
            &[
                &identity.source_id,
                &identity.transfer_id,
                &identity.idempotency_key,
                &descriptor,
                &actor,
                &checkpoint.staging_id,
                &expires,
                &progress,
                &visibility.database_value(),
                &display_name,
                &request_sha256,
                &receiver,
                &now,
                &purpose_json,
            ],
        )
        .map_err(storage_error)?;
        let task = load_task(&mut tx, identity, false)?.ok_or(CoreError::Conflict)?;
        if task.descriptor != checkpoint.descriptor
            || task.actor != checkpoint.actor
            || task.staging_id != checkpoint.staging_id
            || task.request_sha256 != request_sha256
            || task.receiver_intent.as_ref() != receiver_intent
            || task.purpose.as_ref() != purpose
            || task.visibility != visibility
            || task.display_name.as_deref() != display_name
        {
            return Err(CoreError::Conflict);
        }
        tx.commit().map_err(storage_error)?;
        Ok(task)
    }

    pub fn canonical_task(
        &self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<Option<CanonicalTransferTask>, CoreError> {
        identity
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        load_task(&mut *client, identity, false)
    }

    /// One bounded restore reads each proof row once under the task's shared
    /// lock. Hot task/queue/ticket reads never load the chunk table.
    pub fn resume_canonical_task(
        &self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<Option<(CanonicalTransferTask, TransferResumeState)>, CoreError> {
        identity
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        let Some(row) = tx.query_opt(
            "SELECT * FROM yichen_transfer.canonical_tasks WHERE source_id=$1 AND transfer_id=$2 FOR SHARE",
            &[&identity.source_id, &identity.transfer_id],
        ).map_err(storage_error)? else { return Ok(None); };
        let task = parse_task(row)?;
        if task.descriptor.identity != *identity {
            return Err(CoreError::Conflict);
        }
        // A receiver proof is complete remote verification, not local staging
        // chunk evidence. Accepted downloads recover only the original receipt.
        if task.receiver_acceptance.is_some() {
            return Err(CoreError::InvalidState);
        }
        let chunks = tx.query(
            "SELECT chunk_offset,chunk_length,sha256 FROM yichen_transfer.canonical_verified_chunks
             WHERE source_id=$1 AND transfer_id=$2 ORDER BY chunk_offset LIMIT 65537",
            &[&identity.source_id, &identity.transfer_id],
        ).map_err(storage_error)?.into_iter().map(parse_chunk).collect::<Result<Vec<_>,_>>()?;
        if chunks.len() > 65_536 {
            return Err(CoreError::LimitExceeded);
        }
        let checkpoint = task.resume_state(chunks)?;
        tx.commit().map_err(storage_error)?;
        Ok(Some((task, checkpoint)))
    }

    /// CAS protects all task mutations, including the durable commit intent.
    /// A completed receipt is immutable; no missing ACK allows effect replay.
    pub fn save_canonical_task(
        &self,
        identity: &UnifiedTransferIdentity,
        progress: &TransferSessionProgress,
        expected_revision: u64,
        sent_bytes: u64,
        chunk: Option<&VerifiedTransferChunk>,
        receipt: Option<&TransferCommitReceipt>,
        now_unix_ms: u64,
    ) -> Result<CanonicalTransferTask, CoreError> {
        identity
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        let now = database_u64(now_unix_ms)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        let old = load_task(&mut tx, identity, true)?.ok_or(CoreError::Conflict)?;
        if old.revision != expected_revision {
            return Err(CoreError::Conflict);
        }
        let added_chunk = if let Some(chunk) = chunk {
            validate_chunk(&old.descriptor, chunk)?;
            if let Some(previous) = tx.query_opt(
                "SELECT chunk_offset,chunk_length,sha256 FROM yichen_transfer.canonical_verified_chunks
                 WHERE source_id=$1 AND transfer_id=$2 AND chunk_offset=$3",
                &[&identity.source_id, &identity.transfer_id, &database_offset(chunk.offset)?],
            ).map_err(storage_error)? {
                if parse_chunk(previous)? != *chunk { return Err(CoreError::Conflict); }
                None
            } else { Some(chunk) }
        } else {
            None
        };
        validate_update(&old, progress, sent_bytes, added_chunk, receipt)?;
        if let Some(chunk) = added_chunk {
            tx.execute(
                "INSERT INTO yichen_transfer.canonical_verified_chunks
                 (source_id,transfer_id,chunk_offset,chunk_length,sha256) VALUES ($1,$2,$3,$4,$5)",
                &[
                    &identity.source_id,
                    &identity.transfer_id,
                    &database_offset(chunk.offset)?,
                    &(chunk.length as i32),
                    &chunk.sha256,
                ],
            )
            .map_err(storage_error)?;
        }
        let next = old
            .revision
            .checked_add(1)
            .ok_or(CoreError::LimitExceeded)?;
        let revision = database_u64(next)?;
        let disconnected = lifecycle::interruption_after_progress(&old, progress, added_chunk, receipt, now_unix_ms)
            .map(database_u64).transpose()?;
        let activity = database_u64(if added_chunk.is_some() || receipt.is_some() {
            old.last_activity_at_unix_ms.max(now_unix_ms)
        } else { old.last_activity_at_unix_ms })?;
        let progress = json(progress)?;
        let receipt_json = receipt.map(json).transpose()?;
        let sent = i64::try_from(sent_bytes).map_err(|_| CoreError::LimitExceeded)?;
        tx.execute(
            "UPDATE yichen_transfer.canonical_tasks SET progress_json=$3,
             revision=$4, sent_bytes=$5, receipt_json=$6, updated_at_unix_ms=$7,
             disconnected_at_unix_ms=$8,last_activity_at_unix_ms=$9
             WHERE source_id=$1 AND transfer_id=$2",
            &[
                &identity.source_id,
                &identity.transfer_id,
                &progress,
                &revision,
                &sent,
                &receipt_json,
                &now,
                &disconnected,
                &activity,
            ],
        )
        .map_err(storage_error)?;
        let updated = load_task(&mut tx, identity, false)?.ok_or(CoreError::StorageUnavailable)?;
        tx.commit().map_err(storage_error)?;
        Ok(updated)
    }

    /// Server composition re-filters each row for current domain/name/owner
    /// rights. Private personal tasks never enter the shared queue query.
    pub fn shared_canonical_tasks(
        &self,
        source_id: &str,
        after_sequence: u64,
        limit: u32,
    ) -> Result<Vec<CanonicalTransferTask>, CoreError> {
        if limit == 0 || limit > 128 {
            return Err(CoreError::LimitExceeded);
        }
        validate_id(source_id)?;
        let after = i64::try_from(after_sequence).map_err(|_| CoreError::InvalidContract)?;
        let limit = i64::from(limit);
        let mut client = self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        client
            .query(
                "SELECT * FROM yichen_transfer.canonical_tasks WHERE source_id=$1
             AND visibility='shared' AND accepted_sequence>$2
             ORDER BY accepted_sequence LIMIT $3",
                &[&source_id, &after, &limit],
            )
            .map_err(storage_error)?
            .into_iter()
            .map(parse_task)
            .collect()
    }

    /// Call inside the current server/domain authorization fence, after
    /// verifying the exact registered device's received-stream signature.
    /// A wire claim alone is never authority for this private host port.
    pub fn accept_receiver_commit(
        &self,
        claims: &TransferReceivedStreamClaims,
        context: &AuthenticatedTransferContext,
        expected_revision: u64,
        now_unix_ms: u64,
    ) -> Result<CanonicalTransferTask, CoreError> {
        claims.validate().map_err(|_| CoreError::InvalidContract)?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        let identity = &claims.descriptor.identity;
        let now = database_u64(now_unix_ms)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        let old = load_task(&mut tx, identity, true)?.ok_or(CoreError::Conflict)?;
        validate_binding(&old, context)?;
        if old.descriptor != claims.descriptor
            || old.actor != claims.context.actor
            || old.receiver_intent.as_ref() != Some(&claims.receiver)
        {
            return Err(CoreError::Conflict);
        }
        if let Some(acceptance) = &old.receiver_acceptance {
            // Replay returns the historical fact only. Current eligibility is
            // checked by the caller; expiry cannot revoke an accepted intent.
            if acceptance.claims.descriptor != claims.descriptor
                || acceptance.claims.context.actor != claims.context.actor
                || acceptance.claims.receiver != claims.receiver
                || acceptance.claims.sha256 != claims.sha256
            {
                return Err(CoreError::Conflict);
            }
            return Ok(old);
        }
        if old.revision != expected_revision {
            return Err(CoreError::Conflict);
        }
        if now_unix_ms >= old.expires_at_unix_ms {
            return Err(CoreError::Expired);
        }
        let verified = receiver_verified_progress(&old, claims)?;
        let ticket = tx
            .query_opt(
                "SELECT context_json FROM yichen_transfer.task_tickets WHERE ticket_id=$1
             AND source_id=$2 AND transfer_id=$3 AND NOT revoked AND expires_at_unix_ms>$4",
                &[
                    &claims.ticket_id,
                    &identity.source_id,
                    &identity.transfer_id,
                    &now,
                ],
            )
            .map_err(storage_error)?
            .ok_or(CoreError::AuthorizationDenied)?;
        let ticket_context: AuthenticatedTransferContext =
            serde_json::from_value(ticket.get(0)).map_err(|_| CoreError::InvalidContract)?;
        if ticket_context != claims.context || claims.context != *context {
            return Err(CoreError::AuthorizationDenied);
        }
        let next_revision = old
            .revision
            .checked_add(1)
            .ok_or(CoreError::LimitExceeded)?;
        let acceptance = TransferReceiverCommitAcceptance {
            claims: claims.clone(),
            accepted_revision: next_revision,
            accepted_at_unix_ms: now_unix_ms,
        };
        let progress = TransferSessionProgress {
            state: UnifiedTransferState::Committing,
            ..verified
        };
        progress.validate(&old.descriptor)?;
        tx.execute(
            "UPDATE yichen_transfer.canonical_tasks SET progress_json=$3,receiver_acceptance_json=$4,
             revision=$5,updated_at_unix_ms=$6,disconnected_at_unix_ms=NULL,last_activity_at_unix_ms=$7
             WHERE source_id=$1 AND transfer_id=$2",
            &[&identity.source_id, &identity.transfer_id, &json(&progress)?, &json(&acceptance)?,
              &database_u64(next_revision)?, &now, &database_u64(old.last_activity_at_unix_ms.max(now_unix_ms))?],
        ).map_err(storage_error)?;
        let updated = load_task(&mut tx, identity, false)?.ok_or(CoreError::StorageUnavailable)?;
        // A lost ACK here must be resolved by Query of the original task.
        tx.commit().map_err(|_| CoreError::EffectUncertain)?;
        Ok(updated)
    }

    /// The bearer token is returned once by the authenticated control adapter.
    /// Only its hash is stored. Qualification and current task state are separate.
    pub fn create_task_ticket(
        &self,
        identity: &UnifiedTransferIdentity,
        context: &AuthenticatedTransferContext,
        expires_at_unix_ms: u64,
        now_unix_ms: u64,
    ) -> Result<(String, TaskTicketGrant), CoreError> {
        let mut secret = [0u8; 32];
        let mut id = [0u8; 16];
        getrandom::fill(&mut secret).map_err(|_| CoreError::StorageUnavailable)?;
        getrandom::fill(&mut id).map_err(|_| CoreError::StorageUnavailable)?;
        let token = hex(&secret);
        let ticket_id = format!("ticket-{}", hex(&id));
        let context_json = json(context)?;
        let expires = database_u64(expires_at_unix_ms)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let mut tx = client.transaction().map_err(storage_error)?;
        let task = load_task(&mut tx, identity, true)?.ok_or(CoreError::Conflict)?;
        validate_binding(&task, context)?;
        if now_unix_ms == 0
            || expires_at_unix_ms <= now_unix_ms
            || expires_at_unix_ms > task.expires_at_unix_ms
            || !ticketable(task.progress.state)
        {
            return Err(CoreError::Expired);
        }
        tx.execute(
            "INSERT INTO yichen_transfer.task_tickets
             (ticket_id,token_sha256,source_id,transfer_id,context_json,expires_at_unix_ms)
             VALUES ($1,$2,$3,$4,$5,$6)",
            &[
                &ticket_id,
                &sha256(token.as_bytes()),
                &identity.source_id,
                &identity.transfer_id,
                &context_json,
                &expires,
            ],
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok((
            token,
            TaskTicketGrant {
                ticket_id,
                context: context.clone(),
                task,
                expires_at_unix_ms,
            },
        ))
    }

    pub fn task_ticket(&self, token: &str, now_unix_ms: u64) -> Result<TaskTicketGrant, CoreError> {
        if token.len() != 64
            || !token
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(CoreError::AuthorizationDenied);
        }
        self.task_ticket_lookup(&sha256(token.as_bytes()), false, now_unix_ms)
    }

    /// Reauthorize an already authenticated server-side grant without retaining
    /// its bearer. An opaque ticket ID is not a public authentication entry.
    pub fn task_ticket_binding(&self, ticket_id: &str, now_unix_ms: u64) -> Result<TaskTicketGrant, CoreError> {
        validate_id(ticket_id)?;
        self.task_ticket_lookup(ticket_id, true, now_unix_ms)
    }

    fn task_ticket_lookup(&self, key: &str, by_id: bool, now_unix_ms: u64) -> Result<TaskTicketGrant, CoreError> {
        let now = database_u64(now_unix_ms)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let query = if by_id {
            "SELECT ticket_id,context_json,ticket.expires_at_unix_ms AS ticket_expires_at_unix_ms,task.*
             FROM yichen_transfer.task_tickets ticket
             JOIN yichen_transfer.canonical_tasks task USING(source_id,transfer_id)
             WHERE ticket_id=$1 AND NOT revoked AND ticket.expires_at_unix_ms>$2"
        } else {
            "SELECT ticket_id,context_json,ticket.expires_at_unix_ms AS ticket_expires_at_unix_ms,task.*
             FROM yichen_transfer.task_tickets ticket
             JOIN yichen_transfer.canonical_tasks task USING(source_id,transfer_id)
             WHERE token_sha256=$1 AND NOT revoked AND ticket.expires_at_unix_ms>$2"
        };
        let row = client
            .query_opt(
                query,
                &[&key, &now],
            )
            .map_err(storage_error)?
            .ok_or(CoreError::AuthorizationDenied)?;
        let ticket_id = row.get("ticket_id");
        let context: AuthenticatedTransferContext = serde_json::from_value(row.get("context_json"))
            .map_err(|_| CoreError::InvalidContract)?;
        let expires_at_unix_ms = read_u64(&row, "ticket_expires_at_unix_ms")?;
        let task = parse_task(row)?;
        validate_binding(&task, &context)?;
        if !ticketable(task.progress.state) || now_unix_ms >= task.expires_at_unix_ms {
            return Err(CoreError::AuthorizationDenied);
        }
        Ok(TaskTicketGrant {
            ticket_id,
            context,
            task,
            expires_at_unix_ms,
        })
    }

    pub fn revoke_task_tickets(&self, identity: &UnifiedTransferIdentity) -> Result<(), CoreError> {
        identity
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        self.client.lock().map_err(|_| CoreError::StorageUnavailable)?.execute(
            "UPDATE yichen_transfer.task_tickets SET revoked=true WHERE source_id=$1 AND transfer_id=$2 AND NOT revoked",
            &[&identity.source_id, &identity.transfer_id],
        ).map_err(storage_error)?;
        Ok(())
    }

    /// Link an existing legacy job to this one canonical task without migrating
    /// unverified offsets. Old requests remain readable by their original APIs.
    pub fn bind_legacy_task(
        &self,
        remote: bool,
        legacy_transfer_id: &str,
        identity: &UnifiedTransferIdentity,
    ) -> Result<(), CoreError> {
        validate_id(legacy_transfer_id)?;
        identity
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        let sql = if remote {
            "UPDATE yichen_transfer.remote_download_requests SET canonical_source_id=$2,
             canonical_transfer_id=$3 WHERE transfer_id=$1 AND
             (canonical_source_id IS NULL OR (canonical_source_id=$2 AND canonical_transfer_id=$3))"
        } else {
            "UPDATE yichen_transfer.local_requests SET canonical_source_id=$2,
             canonical_transfer_id=$3 WHERE transfer_id=$1 AND
             (canonical_source_id IS NULL OR (canonical_source_id=$2 AND canonical_transfer_id=$3))"
        };
        if self
            .client
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?
            .execute(
                sql,
                &[
                    &legacy_transfer_id,
                    &identity.source_id,
                    &identity.transfer_id,
                ],
            )
            .map_err(storage_error)?
            != 1
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}

fn load_task(
    client: &mut impl GenericClient,
    identity: &UnifiedTransferIdentity,
    locked: bool,
) -> Result<Option<CanonicalTransferTask>, CoreError> {
    let sql = if locked {
        "SELECT * FROM yichen_transfer.canonical_tasks WHERE source_id=$1 AND transfer_id=$2 FOR UPDATE"
    } else {
        "SELECT * FROM yichen_transfer.canonical_tasks WHERE source_id=$1 AND transfer_id=$2"
    };
    let task = client
        .query_opt(sql, &[&identity.source_id, &identity.transfer_id])
        .map_err(storage_error)?
        .map(parse_task)
        .transpose()?;
    if task
        .as_ref()
        .is_some_and(|task| task.descriptor.identity != *identity)
    {
        return Err(CoreError::Conflict);
    }
    Ok(task)
}

fn parse_task(row: Row) -> Result<CanonicalTransferTask, CoreError> {
    let descriptor: UnifiedTransferDescriptor = serde_json::from_value(row.get("descriptor_json"))
        .map_err(|_| CoreError::InvalidContract)?;
    descriptor
        .validate()
        .map_err(|_| CoreError::InvalidContract)?;
    let actor: TransferActor =
        serde_json::from_value(row.get("actor_json")).map_err(|_| CoreError::InvalidContract)?;
    actor.validate().map_err(|_| CoreError::InvalidContract)?;
    if descriptor.identity.source_id != row.get::<_, String>("source_id")
        || descriptor.identity.transfer_id != row.get::<_, String>("transfer_id")
        || descriptor.identity.idempotency_key != row.get::<_, String>("idempotency_key")
    {
        return Err(CoreError::Conflict);
    }
    let receipt = row
        .get::<_, Option<serde_json::Value>>("receipt_json")
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| CoreError::InvalidContract)?;
    let task = CanonicalTransferTask {
        descriptor,
        actor,
        request_sha256: row.get("request_sha256"),
        purpose: row.get::<_, Option<serde_json::Value>>("purpose_json")
            .map(purpose::decode).transpose()?,
        receiver_intent: row
            .get::<_, Option<serde_json::Value>>("receiver_intent_json")
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| CoreError::InvalidContract)?,
        receiver_acceptance: row
            .get::<_, Option<serde_json::Value>>("receiver_acceptance_json")
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| CoreError::InvalidContract)?,
        staging_id: row.get("staging_id"),
        expires_at_unix_ms: read_u64(&row, "expires_at_unix_ms")?,
        progress: serde_json::from_value(row.get("progress_json"))
            .map_err(|_| CoreError::InvalidContract)?,
        visibility: match row.get::<_, &str>("visibility") {
            "private" => TaskVisibility::Private,
            "shared" => TaskVisibility::Shared,
            _ => return Err(CoreError::InvalidContract),
        },
        display_name: row.get("display_name"),
        accepted_sequence: read_u64(&row, "accepted_sequence")?,
        revision: read_u64(&row, "revision")?,
        sent_bytes: read_u64(&row, "sent_bytes")?,
        receipt,
        userdata_finalization: row.get::<_, Option<serde_json::Value>>("userdata_finalization_json")
            .map(userdata_finalization::decode).transpose()?,
        created_at_unix_ms: read_u64(&row, "created_at_unix_ms")?,
        updated_at_unix_ms: read_u64(&row, "updated_at_unix_ms")?,
        disconnected_at_unix_ms: row.get::<_, Option<i64>>("disconnected_at_unix_ms")
            .map(|value| u64::try_from(value).map_err(|_| CoreError::InvalidContract)).transpose()?,
        terminal_reason: match row.get::<_, Option<String>>("terminal_reason").as_deref() {
            None => None,
            Some("disconnected_expired") => Some(CanonicalTransferTerminalReason::DisconnectedExpired),
            _ => return Err(CoreError::InvalidContract),
        },
        cache_retired_at_unix_ms: row.get::<_, Option<i64>>("cache_retired_at_unix_ms")
            .map(|value| u64::try_from(value).map_err(|_| CoreError::InvalidContract)).transpose()?,
        last_activity_at_unix_ms: read_u64(&row, "last_activity_at_unix_ms")?,
    };
    validate_transfer_sha256(&task.request_sha256).map_err(|_| CoreError::InvalidContract)?;
    if let Some(purpose) = &task.purpose { purpose.validate_task(&task.descriptor, &task.actor)?; }
    validate_id(&task.staging_id)?;
    if task.expires_at_unix_ms == 0
        || task
            .descriptor
            .total_bytes
            .div_ceil(u64::from(task.descriptor.chunk_bytes))
            > 65_536
    {
        return Err(CoreError::InvalidContract);
    }
    task.progress.validate(&task.descriptor)?;
    if task.terminal_reason.is_some() && (task.progress.state != UnifiedTransferState::Failed
        || task.disconnected_at_unix_ms.is_none() || task.receiver_acceptance.is_some() || task.receipt.is_some())
        || task.cache_retired_at_unix_ms.is_some() && task.terminal_reason.is_none()
            &&!task.conversation_media_staging_retirement_eligible() {
        return Err(CoreError::InvalidContract);
    }
    if let Some(intent) = &task.receiver_intent {
        intent.validate().map_err(|_| CoreError::InvalidContract)?;
        if intent.destination != task.descriptor.sink {
            return Err(CoreError::Conflict);
        }
    }
    if let Some(acceptance) = &task.receiver_acceptance {
        acceptance
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        if acceptance.claims.descriptor != task.descriptor
            || acceptance.claims.context.actor != task.actor
            || task.receiver_intent.as_ref() != Some(&acceptance.claims.receiver)
            || task.progress.verified_sha256.as_ref() != Some(&acceptance.claims.sha256)
            || acceptance.accepted_revision > task.revision
        {
            return Err(CoreError::Conflict);
        }
    }
    if task.receipt.is_some() != (task.progress.state == UnifiedTransferState::Completed) {
        return Err(CoreError::InvalidContract);
    }
    if let Some(receipt) = &task.receipt {
        validate_receipt(&task, receipt)?;
    }
    if task.userdata_finalization.is_some() {
        userdata_finalization::validate_completed_task(&task)?;
    }
    Ok(task)
}

fn validate_binding(
    task: &CanonicalTransferTask,
    context: &AuthenticatedTransferContext,
) -> Result<(), CoreError> {
    context.validate().map_err(|_| CoreError::InvalidContract)?;
    if task.actor != context.actor || task.descriptor.identity.source_id != context.source_id {
        return Err(CoreError::Conflict);
    }
    Ok(())
}

pub(super) fn validate_update(
    old: &CanonicalTransferTask,
    progress: &TransferSessionProgress,
    sent_bytes: u64,
    chunk: Option<&VerifiedTransferChunk>,
    receipt: Option<&TransferCommitReceipt>,
) -> Result<(), CoreError> {
    progress.validate(&old.descriptor)?;
    let increment = chunk.map_or(0, |chunk| u64::from(chunk.length));
    if sent_bytes < old.sent_bytes
        || sent_bytes > old.descriptor.total_bytes
        || !allowed_transition(old.progress.state, progress.state)
        || progress.verified_bytes != old.progress.verified_bytes + increment
        || progress.verified_chunk_count
            != old.progress.verified_chunk_count + u32::from(chunk.is_some())
        || chunk.is_some()
            && (!matches!(
                old.progress.state,
                UnifiedTransferState::Admitted | UnifiedTransferState::Transferring
            ) || progress.state != UnifiedTransferState::Transferring)
        || old
            .progress
            .verified_sha256
            .as_ref()
            .is_some_and(|digest| progress.verified_sha256.as_ref() != Some(digest))
            && !(old.progress.state == UnifiedTransferState::Verifying
                && progress.state == UnifiedTransferState::Admitted
                && progress.verified_sha256.is_none())
        || old
            .receipt
            .as_ref()
            .is_some_and(|old_receipt| Some(old_receipt) != receipt)
        || old.receiver_acceptance.is_some()
            && !matches!(
                progress.state,
                UnifiedTransferState::Committing
                    | UnifiedTransferState::EffectUncertain
                    | UnifiedTransferState::Completed
            )
    {
        return Err(CoreError::Conflict);
    }
    if receipt.is_some() != (progress.state == UnifiedTransferState::Completed) {
        return Err(CoreError::InvalidContract);
    }
    if let Some(receipt) = receipt {
        let mut completed = old.clone();
        completed.progress = progress.clone();
        validate_receipt(&completed, receipt)?;
    }
    Ok(())
}

fn receiver_verified_progress(
    task: &CanonicalTransferTask,
    claims: &TransferReceivedStreamClaims,
) -> Result<TransferSessionProgress, CoreError> {
    if !matches!(
        task.progress.state,
        UnifiedTransferState::Admitted
            | UnifiedTransferState::Transferring
            | UnifiedTransferState::Verifying
    ) || task
        .progress
        .verified_sha256
        .as_ref()
        .is_some_and(|hash| hash != &claims.sha256)
    {
        return Err(CoreError::InvalidState);
    }
    // The composition has checked this exact device's signature, complete
    // receiver coverage and current source fence. Sent bytes never prove this.
    let verified = TransferSessionProgress {
        state: UnifiedTransferState::Verifying,
        verified_bytes: task.descriptor.total_bytes,
        verified_chunk_count: u32::try_from(
            task.descriptor
                .total_bytes
                .div_ceil(u64::from(task.descriptor.chunk_bytes)),
        )
        .map_err(|_| CoreError::LimitExceeded)?,
        verified_sha256: Some(claims.sha256.clone()),
    };
    verified.validate(&task.descriptor)?;
    Ok(verified)
}

pub(super) fn validate_receipt(
    task: &CanonicalTransferTask,
    receipt: &TransferCommitReceipt,
) -> Result<(), CoreError> {
    receipt.validate().map_err(|_| CoreError::ReceiptMismatch)?;
    let descriptor = &task.descriptor;
    if receipt.identity != descriptor.identity
        || receipt.actor != task.actor
        || receipt.object.domain != descriptor.sink.domain
        || receipt.object.object_id != descriptor.sink.object_id
        || receipt.object.binding_generation != descriptor.sink.binding_generation
        || receipt.size_bytes != descriptor.total_bytes
        || task.progress.verified_sha256.as_ref() != Some(&receipt.sha256)
        || descriptor
            .expected_sha256
            .as_ref()
            .is_some_and(|sha| sha != &receipt.sha256)
        || task
            .receiver_acceptance
            .as_ref()
            .is_some_and(|accepted| receipt.storage_owner != accepted.claims.receiver.storage_owner)
    {
        return Err(CoreError::ReceiptMismatch);
    }
    Ok(())
}

fn allowed_transition(from: UnifiedTransferState, to: UnifiedTransferState) -> bool {
    use UnifiedTransferState::*;
    if from == to {
        return true;
    }
    match from {
        Queued => matches!(
            to,
            Admitted | Paused | Disconnected | Cancelled | Revoked | Failed
        ),
        Admitted | Transferring => matches!(
            to,
            Transferring | Verifying | Paused | Disconnected | Cancelled | Revoked | Failed
        ),
        Paused | Disconnected => matches!(to, Admitted | Cancelled | Revoked | Failed),
        Verifying => matches!(to, Admitted | Committing | Cancelled | Revoked | Failed),
        Committing => matches!(to, Completed | EffectUncertain | Revoked | Failed),
        EffectUncertain => to == Completed,
        Completed | Failed | Cancelled | Revoked => false,
    }
}

fn ticketable(state: UnifiedTransferState) -> bool {
    matches!(
        state,
        UnifiedTransferState::Queued
            | UnifiedTransferState::Admitted
            | UnifiedTransferState::Transferring
            | UnifiedTransferState::Paused
            | UnifiedTransferState::Disconnected
            | UnifiedTransferState::Verifying
    )
}
fn validate_id(id: &str) -> Result<(), CoreError> {
    yichen_contracts::UnifiedTransferIdentity {
        protocol_version: 1,
        source_id: id.into(),
        transfer_id: id.into(),
        idempotency_key: id.into(),
    }
    .validate()
    .map_err(|_| CoreError::InvalidContract)
}
fn json(value: &impl Serialize) -> Result<serde_json::Value, CoreError> {
    serde_json::to_value(value).map_err(|_| CoreError::InvalidContract)
}
fn database_u64(value: u64) -> Result<i64, CoreError> {
    if value == 0 {
        return Err(CoreError::InvalidContract);
    }
    i64::try_from(value).map_err(|_| CoreError::LimitExceeded)
}
fn database_offset(value: u64) -> Result<i64, CoreError> {
    i64::try_from(value).map_err(|_| CoreError::LimitExceeded)
}
fn parse_chunk(row: Row) -> Result<VerifiedTransferChunk, CoreError> {
    Ok(VerifiedTransferChunk {
        offset: read_u64(&row, "chunk_offset")?,
        length: u32::try_from(row.get::<_, i32>("chunk_length"))
            .map_err(|_| CoreError::InvalidContract)?,
        sha256: row.get("sha256"),
    })
}
fn validate_chunk(
    descriptor: &UnifiedTransferDescriptor,
    chunk: &VerifiedTransferChunk,
) -> Result<(), CoreError> {
    if descriptor
        .chunk_length(chunk.offset)
        .map_err(|_| CoreError::InvalidContract)?
        != chunk.length
    {
        return Err(CoreError::Conflict);
    }
    validate_transfer_sha256(&chunk.sha256).map_err(|_| CoreError::InvalidContract)
}
fn read_u64(row: &Row, name: &str) -> Result<u64, CoreError> {
    u64::try_from(row.get::<_, i64>(name)).map_err(|_| CoreError::InvalidContract)
}
fn storage_error(_: postgres::Error) -> CoreError {
    CoreError::StorageUnavailable
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uncertain_commit_is_query_only_and_terminal_effect_never_restarts() {
        use UnifiedTransferState::*;
        assert!(allowed_transition(Verifying, Committing));
        assert!(allowed_transition(Committing, EffectUncertain));
        assert!(allowed_transition(EffectUncertain, Completed));
        for to in [
            Queued,
            Admitted,
            Transferring,
            Verifying,
            Committing,
            Cancelled,
            Failed,
        ] {
            assert!(!allowed_transition(EffectUncertain, to));
            assert!(!allowed_transition(Completed, to));
        }
    }
}
