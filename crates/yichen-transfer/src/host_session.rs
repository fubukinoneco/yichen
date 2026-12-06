//! Durable orchestration of the neutral core. Only the application's canonical
//! host owns this journal; a download receiver owns staging and a domain receipt.
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use yichen_contracts::{
    AuthenticatedTransferContext, TransferCommitReceipt, TransferReceiverIntent,
    TransferResumeState, UnifiedTransferDescriptor, UnifiedTransferIdentity, UnifiedTransferState,
    VerifiedTransferChunk,
};

use super::{
    CanonicalTransferPurpose, CanonicalTransferTask, PostgresTransferStore, SharedTransferScheduler, TaskVisibility,
};
use crate::core::{
    AuthorizationGuard, AuthorizationPoint, ChunkAcceptance, CommitRequest, CoreError, CoreLimits,
    TransferSession, TransferSessionProgress, TransferSink, TransferSource,
};
use crate::scheduler::{ScheduledTransfer, TrafficClass};

#[path = "host_session_cancellation.rs"]
mod cancellation;

pub trait CanonicalTaskJournal: Send + Sync {
    fn task(
        &self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<Option<CanonicalTransferTask>, CoreError>;
    fn resume(
        &self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<Option<(CanonicalTransferTask, TransferResumeState)>, CoreError>;
    fn create(
        &self,
        checkpoint: &TransferResumeState,
        context: &AuthenticatedTransferContext,
        request_sha256: &str,
        receiver_intent: Option<&TransferReceiverIntent>,
        visibility: TaskVisibility,
        display_name: Option<&str>,
        now: u64,
    ) -> Result<CanonicalTransferTask, CoreError>;
    fn create_with_purpose(
        &self, checkpoint: &TransferResumeState, context: &AuthenticatedTransferContext,
        request_sha256: &str, receiver_intent: Option<&TransferReceiverIntent>,
        purpose: Option<&CanonicalTransferPurpose>, visibility: TaskVisibility,
        display_name: Option<&str>, now: u64,
    ) -> Result<CanonicalTransferTask, CoreError> {
        if purpose.is_some() { return Err(CoreError::InvalidContract); }
        self.create(checkpoint, context, request_sha256, receiver_intent, visibility, display_name, now)
    }
    fn save(
        &self,
        identity: &UnifiedTransferIdentity,
        progress: &TransferSessionProgress,
        revision: u64,
        sent_bytes: u64,
        chunk: Option<&VerifiedTransferChunk>,
        receipt: Option<&TransferCommitReceipt>,
        now: u64,
    ) -> Result<CanonicalTransferTask, CoreError>;
    fn renew_lease(&self, _identity: &UnifiedTransferIdentity, _context: &AuthenticatedTransferContext,
        _revision: u64, _expiry: u64, _now: u64) -> Result<CanonicalTransferTask, CoreError> {
        Err(CoreError::SourceUnavailable)
    }
    fn range_succeeded(&self, identity: &UnifiedTransferIdentity, _context: &AuthenticatedTransferContext,
        revision: u64, _now: u64) -> Result<CanonicalTransferTask, CoreError> {
        let task = self.task(identity)?.ok_or(CoreError::Conflict)?;
        if task.revision != revision { return Err(CoreError::Conflict); }
        if task.disconnected_at_unix_ms.is_some() { return Err(CoreError::SourceUnavailable); }
        Ok(task)
    }
}

impl CanonicalTaskJournal for PostgresTransferStore {
    fn task(
        &self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<Option<CanonicalTransferTask>, CoreError> {
        self.canonical_task(identity)
    }
    fn resume(
        &self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<Option<(CanonicalTransferTask, TransferResumeState)>, CoreError> {
        self.resume_canonical_task(identity)
    }
    fn create(
        &self,
        checkpoint: &TransferResumeState,
        context: &AuthenticatedTransferContext,
        request_sha256: &str,
        receiver_intent: Option<&TransferReceiverIntent>,
        visibility: TaskVisibility,
        display_name: Option<&str>,
        now: u64,
    ) -> Result<CanonicalTransferTask, CoreError> {
        self.create_canonical_task(
            checkpoint,
            context,
            request_sha256,
            receiver_intent,
            visibility,
            display_name,
            now,
        )
    }
    fn create_with_purpose(
        &self, checkpoint: &TransferResumeState, context: &AuthenticatedTransferContext,
        request_sha256: &str, receiver_intent: Option<&TransferReceiverIntent>,
        purpose: Option<&CanonicalTransferPurpose>, visibility: TaskVisibility,
        display_name: Option<&str>, now: u64,
    ) -> Result<CanonicalTransferTask, CoreError> {
        self.create_canonical_task_with_purpose(checkpoint, context, request_sha256,
            receiver_intent, purpose, visibility, display_name, now)
    }
    fn save(
        &self,
        identity: &UnifiedTransferIdentity,
        progress: &TransferSessionProgress,
        revision: u64,
        sent_bytes: u64,
        chunk: Option<&VerifiedTransferChunk>,
        receipt: Option<&TransferCommitReceipt>,
        now: u64,
    ) -> Result<CanonicalTransferTask, CoreError> {
        self.save_canonical_task(
            identity, progress, revision, sent_bytes, chunk, receipt, now,
        )
    }
    fn renew_lease(&self, identity: &UnifiedTransferIdentity, context: &AuthenticatedTransferContext,
        revision: u64, expiry: u64, now: u64) -> Result<CanonicalTransferTask, CoreError> {
        self.renew_canonical_task_lease(identity, context, revision, expiry, now)
    }
    fn range_succeeded(&self, identity: &UnifiedTransferIdentity, context: &AuthenticatedTransferContext,
        revision: u64, now: u64) -> Result<CanonicalTransferTask, CoreError> {
        self.record_canonical_range_success(identity, context, revision, now)
    }
}

pub struct PersistedTransferSession {
    core: TransferSession,
    task: CanonicalTransferTask,
    journal: Arc<dyn CanonicalTaskJournal>,
    scheduler: SharedTransferScheduler,
    context: AuthenticatedTransferContext,
    stale: bool,
}

impl PersistedTransferSession {
    /// Recovery uses an owned domain receipt port, never a staging/source reopen.
    /// A successful effect may already have consumed both staging and its lease.
    pub fn recover_persisted_receipt(
        journal: &dyn CanonicalTaskJournal,
        identity: &UnifiedTransferIdentity,
        context: &AuthenticatedTransferContext,
        now: u64,
        guard: &dyn AuthorizationGuard,
        receipt_port: &mut dyn TransferSink,
    ) -> Result<Option<CanonicalTransferTask>, CoreError> {
        let task = journal.task(identity)?.ok_or(CoreError::Conflict)?;
        let descriptor = &task.descriptor;
        if task.actor != context.actor || identity.source_id != context.source_id {
            return Err(CoreError::AuthorizationDenied);
        }
        guard.authorize(context, descriptor, AuthorizationPoint::RecoverReceipt)?;
        let storage_owner = receipt_port.expected_storage_owner(descriptor, context)?;
        if let Some(receipt) = &task.receipt {
            super::task_store::validate_receipt(&task, receipt)?;
            if receipt.storage_owner != storage_owner {
                return Err(CoreError::ReceiptMismatch);
            }
            return Ok(Some(task));
        }
        if !matches!(
            task.progress.state,
            UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain
        ) {
            return Err(CoreError::InvalidState);
        }
        let Some(receipt) = receipt_port.lookup_receipt(descriptor, context)? else {
            return Ok(None);
        };
        super::task_store::validate_receipt(&task, &receipt)?;
        if receipt.storage_owner != storage_owner {
            return Err(CoreError::ReceiptMismatch);
        }
        guard.authorize(context, descriptor, AuthorizationPoint::RecoverReceipt)?;
        let mut completed = task.progress.clone();
        completed.state = UnifiedTransferState::Completed;
        match journal.save(
            identity,
            &completed,
            task.revision,
            task.sent_bytes,
            None,
            Some(&receipt),
            now,
        ) {
            Ok(task) => Ok(Some(task)),
            Err(CoreError::Conflict) => {
                let current = journal.task(identity)?.ok_or(CoreError::Conflict)?;
                guard.authorize(context, descriptor, AuthorizationPoint::RecoverReceipt)?;
                if current.receipt.as_ref() == Some(&receipt) {
                    Ok(Some(current))
                } else {
                    Err(CoreError::Conflict)
                }
            }
            Err(_) => Err(CoreError::EffectUncertain),
        }
    }

    pub fn enqueue(
        journal: Arc<dyn CanonicalTaskJournal>,
        scheduler: SharedTransferScheduler,
        descriptor: UnifiedTransferDescriptor,
        context: AuthenticatedTransferContext,
        request_sha256: &str,
        receiver_intent: Option<&TransferReceiverIntent>,
        staging_id: String,
        expires_at_unix_ms: u64,
        now: u64,
        limits: CoreLimits,
        guard: &dyn AuthorizationGuard,
        visibility: TaskVisibility,
        display_name: Option<&str>,
    ) -> Result<Self, CoreError> {
        Self::enqueue_with_purpose(journal, scheduler, descriptor, context, request_sha256,
            receiver_intent, None, staging_id, expires_at_unix_ms, now, limits, guard,
            visibility, display_name)
    }

    pub fn enqueue_with_purpose(
        journal: Arc<dyn CanonicalTaskJournal>,
        scheduler: SharedTransferScheduler,
        descriptor: UnifiedTransferDescriptor,
        context: AuthenticatedTransferContext,
        request_sha256: &str,
        receiver_intent: Option<&TransferReceiverIntent>,
        purpose: Option<&CanonicalTransferPurpose>,
        staging_id: String,
        expires_at_unix_ms: u64,
        now: u64,
        limits: CoreLimits,
        guard: &dyn AuthorizationGuard,
        visibility: TaskVisibility,
        display_name: Option<&str>,
    ) -> Result<Self, CoreError> {
        let core = TransferSession::enqueue(
            descriptor,
            context.clone(),
            staging_id,
            expires_at_unix_ms,
            now,
            limits,
            guard,
        )?;
        let initial = core.checkpoint();
        let task = journal.create_with_purpose(
            &initial,
            &context,
            request_sha256,
            receiver_intent,
            purpose,
            visibility,
            display_name,
            now,
        )?;
        if task.progress != core.progress() || task.receipt.is_some() || task.purpose.as_ref() != purpose {
            return Err(CoreError::Conflict);
        }
        Ok(Self {
            core,
            task,
            journal,
            scheduler,
            context,
            stale: false,
        })
    }

    pub fn restore(
        journal: Arc<dyn CanonicalTaskJournal>,
        scheduler: SharedTransferScheduler,
        identity: &UnifiedTransferIdentity,
        context: AuthenticatedTransferContext,
        now: u64,
        limits: CoreLimits,
        guard: &dyn AuthorizationGuard,
        source: &dyn TransferSource,
        sink: &mut dyn TransferSink,
    ) -> Result<Self, CoreError> {
        let (task, checkpoint) = journal.resume(identity)?.ok_or(CoreError::Conflict)?;
        let core = TransferSession::restore(
            checkpoint,
            task.descriptor.clone(),
            context.clone(),
            now,
            limits,
            guard,
            source,
            sink,
        )?;
        let mut session = Self {
            core,
            task,
            journal,
            scheduler,
            context,
            stale: false,
        };
        // In particular, a persisted Committing intent becomes query-only
        // EffectUncertain before any recovered worker can reach a domain effect.
        session.persist(now, None)?;
        Ok(session)
    }

    pub fn task(&self) -> &CanonicalTransferTask {
        &self.task
    }
    pub fn checkpoint(&self) -> TransferResumeState {
        self.core.checkpoint()
    }

    pub fn renew_technical_lease(&mut self, expiry: u64, now: u64,
        guard: &dyn AuthorizationGuard) -> Result<(), CoreError> {
        self.ensure_current()?;
        self.core.extend_technical_lease(expiry, now, guard)?;
        match self.journal.renew_lease(&self.task.descriptor.identity, &self.context, self.task.revision, expiry, now) {
            Ok(task) if same_task_binding(&task, &self.task) && task.progress == self.core.progress()
                && task.expires_at_unix_ms == self.core.checkpoint().expires_at_unix_ms
                && task.disconnected_at_unix_ms == self.task.disconnected_at_unix_ms
                && task.last_activity_at_unix_ms == self.task.last_activity_at_unix_ms
                && task.revision >= self.task.revision
                && task.revision <= self.task.revision.saturating_add(1) => {
                self.task = task;
                Ok(())
            }
            Ok(_) => { self.stale = true; Err(CoreError::Conflict) }
            Err(error) => { self.stale = true; Err(error) }
        }
    }

    pub fn admit(&mut self, now: u64, guard: &dyn AuthorizationGuard) -> Result<(), CoreError> {
        self.ensure_current()?;
        self.core.admit(now, guard)?;
        self.persist(now, None)
    }

    pub fn pause(&mut self, disconnected: bool, now: u64) -> Result<(), CoreError> {
        self.ensure_current()?;
        self.core.pause(disconnected)?;
        self.persist(now, None)
    }

    pub fn receive_chunk(
        &mut self,
        source_version: &str,
        offset: u64,
        bytes: &[u8],
        digest: &str,
        now: u64,
        deadline: Instant,
        cancelled: &AtomicBool,
        guard: &dyn AuthorizationGuard,
        sink: &mut dyn TransferSink,
    ) -> Result<ChunkAcceptance, CoreError> {
        self.ensure_current()?;
        guard.authorize(
            &self.context,
            self.core.descriptor(),
            crate::core::AuthorizationPoint::WriteStaging,
        )?;
        let _quantum = self
            .scheduler
            .acquire(self.scheduled(), deadline, cancelled)?;
        let accepted =
            self.core
                .receive_chunk(source_version, offset, bytes, digest, now, guard, sink)?;
        // Sink atomic/durable chunk completion precedes its journal evidence.
        if accepted == ChunkAcceptance::Stored {
            let chunk = self
                .core
                .verified_chunk(offset)
                .cloned()
                .ok_or(CoreError::InvalidState)?;
            self.persist(now, Some(&chunk))?;
        } else {
            match self.journal.range_succeeded(&self.task.descriptor.identity, &self.context, self.task.revision, now) {
                Ok(task) if same_task_binding(&task, &self.task)
                    && task.progress == self.core.progress() && task.expires_at_unix_ms == self.task.expires_at_unix_ms
                    && task.disconnected_at_unix_ms.is_none() && task.last_activity_at_unix_ms >= self.task.last_activity_at_unix_ms
                    && task.revision >= self.task.revision && task.revision <= self.task.revision.saturating_add(1) => self.task = task,
                Ok(_) => { self.stale = true; return Err(CoreError::Conflict); }
                Err(error) => { self.stale = true; return Err(error); }
            }
        }
        Ok(accepted)
    }

    pub fn transfer_next(
        &mut self,
        now: u64,
        deadline: Instant,
        cancelled: &AtomicBool,
        guard: &dyn AuthorizationGuard,
        source: &mut dyn TransferSource,
        sink: &mut dyn TransferSink,
    ) -> Result<bool, CoreError> {
        self.ensure_current()?;
        guard.authorize(
            &self.context,
            self.core.descriptor(),
            crate::core::AuthorizationPoint::ReadSource,
        )?;
        let _quantum = self
            .scheduler
            .acquire(self.scheduled(), deadline, cancelled)?;
        let offset = self.core.next_missing_offset();
        let transferred = self.core.transfer_next(now, guard, source, sink)?;
        if transferred {
            let chunk = self
                .core
                .verified_chunk(offset.ok_or(CoreError::InvalidState)?)
                .cloned()
                .ok_or(CoreError::InvalidState)?;
            self.persist(now, Some(&chunk))?;
        }
        Ok(transferred)
    }

    pub fn verify(
        &mut self,
        digest: &str,
        now: u64,
        guard: &dyn AuthorizationGuard,
        source: &dyn TransferSource,
        sink: &mut dyn TransferSink,
    ) -> Result<String, CoreError> {
        self.ensure_current()?;
        let result = self.core.verify(digest, now, guard, source, sink);
        self.persist(now, None)?;
        result
    }

    pub fn verify_received(
        &mut self,
        now: u64,
        guard: &dyn AuthorizationGuard,
        source: &dyn TransferSource,
        sink: &mut dyn TransferSink,
    ) -> Result<String, CoreError> {
        self.ensure_current()?;
        let result = self.core.verify_received(now, guard, source, sink);
        self.persist(now, None)?;
        result
    }

    pub fn commit(
        &mut self,
        now: u64,
        guard: &dyn AuthorizationGuard,
        source: &dyn TransferSource,
        sink: &mut dyn TransferSink,
    ) -> Result<TransferCommitReceipt, CoreError> {
        self.ensure_current()?;
        let mut intent = self.core.progress();
        intent.state = UnifiedTransferState::Committing;
        intent
            .validate(self.core.descriptor())
            .map_err(|_| CoreError::InvalidState)?;
        let mut journaled = JournaledSink {
            inner: sink,
            journal: self.journal.as_ref(),
            intent,
            identity: &self.task.descriptor.identity,
            previous_revision: self.task.revision,
            sent_bytes: self.task.sent_bytes,
            now,
            persisted_intent: None,
        };
        // There is no quantum/network permit here. Final domain effects use
        // their own ordered admission, only after complete content verification.
        let result = self.core.commit(now, guard, source, &mut journaled);
        match journaled.persisted_intent.take() {
            Some(intent) => self.task = intent,
            None => {
                // The effect was not entered; a lost DB ACK may still have
                // recorded intent. Re-resolve the original task, not a new op.
                self.stale = true;
                return result;
            }
        }
        if self.persist(now, None).is_err() {
            self.stale = true;
            return Err(CoreError::EffectUncertain);
        }
        result
    }

    pub fn recover_receipt(
        &mut self,
        now: u64,
        guard: &dyn AuthorizationGuard,
        sink: &mut dyn TransferSink,
    ) -> Result<Option<TransferCommitReceipt>, CoreError> {
        self.ensure_current()?;
        let receipt = self.core.recover_receipt(now, guard, sink)?;
        if receipt.is_some() {
            self.persist(now, None)?;
        }
        Ok(receipt)
    }

    fn persist(
        &mut self,
        now: u64,
        chunk: Option<&VerifiedTransferChunk>,
    ) -> Result<(), CoreError> {
        match self.journal.save(
            &self.task.descriptor.identity,
            &self.core.progress(),
            self.task.revision,
            self.task.sent_bytes,
            chunk,
            self.core.receipt(),
            now,
        ) {
            Ok(task) => {
                self.task = task;
                Ok(())
            }
            Err(error) => {
                self.stale = true;
                Err(error)
            }
        }
    }
    fn ensure_current(&self) -> Result<(), CoreError> {
        if self.stale {
            Err(CoreError::Conflict)
        } else {
            Ok(())
        }
    }
    fn scheduled(&self) -> ScheduledTransfer {
        let principal = match &self.context.actor {
            yichen_contracts::TransferActor::LocalCaller { caller_id, .. } => caller_id,
            yichen_contracts::TransferActor::ServerMember { member_id, .. } => member_id,
            yichen_contracts::TransferActor::TrustedDevice { owner_id, .. } => owner_id,
        };
        let identity = &self.core.descriptor().identity;
        // Length framing avoids concatenation collisions across two source
        // hosts using the same task identifier.
        ScheduledTransfer {
            transfer_id: crate::integrity::sha256(
                format!(
                    "{}:{}{}",
                    identity.source_id.len(),
                    identity.source_id,
                    identity.transfer_id
                )
                .as_bytes(),
            ),
            source_id: identity.source_id.clone(),
            principal_id: principal.clone(),
            class: TrafficClass::Bulk,
            quantum_bytes: self.core.descriptor().chunk_bytes,
        }
    }
}

fn same_task_binding(left: &CanonicalTransferTask, right: &CanonicalTransferTask) -> bool {
    left.descriptor == right.descriptor && left.actor == right.actor && left.staging_id == right.staging_id
        && left.request_sha256 == right.request_sha256 && left.receiver_intent == right.receiver_intent
        && left.receiver_acceptance == right.receiver_acceptance && left.receipt == right.receipt
        && left.accepted_sequence == right.accepted_sequence && left.visibility == right.visibility
        && left.display_name == right.display_name && left.created_at_unix_ms == right.created_at_unix_ms
        && left.terminal_reason == right.terminal_reason && left.cache_retired_at_unix_ms == right.cache_retired_at_unix_ms
}

struct JournaledSink<'a> {
    inner: &'a mut dyn TransferSink,
    journal: &'a dyn CanonicalTaskJournal,
    intent: TransferSessionProgress,
    identity: &'a UnifiedTransferIdentity,
    previous_revision: u64,
    sent_bytes: u64,
    now: u64,
    persisted_intent: Option<CanonicalTransferTask>,
}

impl TransferSink for JournaledSink<'_> {
    fn expected_storage_owner(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<String, CoreError> {
        self.inner.expected_storage_owner(descriptor, context)
    }
    fn write_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        self.inner
            .write_chunk(descriptor, staging_id, offset, bytes)
    }
    fn read_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.inner
            .read_chunk(descriptor, staging_id, offset, length)
    }
    fn read_resume_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.inner
            .read_resume_chunk(descriptor, staging_id, offset, length)
    }
    fn commit(
        &mut self,
        request: CommitRequest<'_>,
        context: &AuthenticatedTransferContext,
        guard: &dyn AuthorizationGuard,
    ) -> Result<TransferCommitReceipt, CoreError> {
        self.persisted_intent = Some(
            self.journal
                .save(
                    self.identity,
                    &self.intent,
                    self.previous_revision,
                    self.sent_bytes,
                    None,
                    None,
                    self.now,
                )
                .map_err(|error| {
                    if error == CoreError::StorageUnavailable {
                        // The commit-intent transaction may have succeeded before its ACK
                        // was lost. Resolve this exact task; do not dispatch a new effect.
                        CoreError::EffectUncertain
                    } else {
                        error
                    }
                })?,
        );
        let task = self
            .persisted_intent
            .as_ref()
            .ok_or(CoreError::InvalidState)?;
        let fenced_guard = CanonicalCommitGuard {
            current: guard,
            journal: self.journal,
            task,
        };
        self.inner
            .commit(request, context, &fenced_guard)
            .map_err(|error| {
                if error == CoreError::StorageUnavailable {
                    CoreError::EffectUncertain
                } else {
                    error
                }
            })
    }
    fn lookup_receipt(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<Option<TransferCommitReceipt>, CoreError> {
        self.inner.lookup_receipt(descriptor, context)
    }
}

struct CanonicalCommitGuard<'a> {
    current: &'a dyn AuthorizationGuard,
    journal: &'a dyn CanonicalTaskJournal,
    task: &'a CanonicalTransferTask,
}

impl AuthorizationGuard for CanonicalCommitGuard<'_> {
    fn authorize(
        &self,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint,
    ) -> Result<(), CoreError> {
        self.current.authorize(context, descriptor, point)?;
        if point == AuthorizationPoint::Commit {
            let current = self
                .journal
                .task(&descriptor.identity)?
                .ok_or(CoreError::Conflict)?;
            if current.revision != self.task.revision
                || current.progress.state != UnifiedTransferState::Committing
                || current != *self.task
                || current.actor != context.actor
            {
                return Err(CoreError::Conflict);
            }
            self.current.authorize(context, descriptor, point)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "host_session_tests.rs"]
mod tests;
