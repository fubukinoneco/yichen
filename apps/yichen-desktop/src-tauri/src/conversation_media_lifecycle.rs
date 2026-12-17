//! Technical range ownership only. The original canonical journal retains all
//! interruption, receipt and retirement facts and the original maintenance slot.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct MediaTaskActivity {
    descriptor: UnifiedTransferDescriptor,
    context: Mutex<AuthenticatedTransferContext>,
    pub(super) ranges: Arc<activity::TaskRangeCounter>,
    release_requested: AtomicBool,
}

pub(super) struct MediaLifecycle {
    entries: Mutex<BTreeMap<String, Arc<MediaTaskActivity>>>,
    pub(super) maintenance: Arc<lifecycle::MaintenanceState>,
}

impl Default for MediaLifecycle {
    fn default() -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
            maintenance: Arc::new(lifecycle::MaintenanceState::default()),
        }
    }
}

impl ConversationMediaTransferService {
    pub(super) fn activity_by_id(&self, id: &str) -> Result<Arc<MediaTaskActivity>, CoreError> {
        self.lifecycle
            .entries
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?
            .get(id)
            .cloned()
            .ok_or(CoreError::SourceUnavailable)
    }
    pub(super) fn activity(
        &self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<Arc<MediaTaskActivity>, CoreError> {
        let entry = self.activity_by_id(&identity.transfer_id)?;
        if entry.descriptor.identity != *identity {
            return Err(CoreError::Conflict);
        }
        Ok(entry)
    }
    pub(super) fn bind_activity(
        &self,
        task: &CanonicalTransferTask,
        context: &AuthenticatedTransferContext,
    ) -> Result<(), CoreError> {
        self.binding(task)?;
        let entry = {
            let mut entries = self
                .lifecycle
                .entries
                .lock()
                .map_err(|_| CoreError::StorageUnavailable)?;
            if let Some(entry) = entries.get(&task.descriptor.identity.transfer_id) {
                entry.clone()
            } else {
                if entries.len() >= TASK_LIMIT {
                    return Err(CoreError::LimitExceeded);
                }
                let entry = Arc::new(MediaTaskActivity {
                    descriptor: task.descriptor.clone(),
                    context: Mutex::new(context.clone()),
                    ranges: Arc::new(activity::TaskRangeCounter::for_context(
                        context,
                        &self.lifecycle.maintenance,
                    )),
                    release_requested: AtomicBool::new(false),
                });
                entries.insert(task.descriptor.identity.transfer_id.clone(), entry.clone());
                entry
            }
        };
        if entry.descriptor != task.descriptor {
            return Err(CoreError::Conflict);
        }
        if *entry
            .context
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?
            != *context
        {
            self.consume_observed_loss(&task.descriptor.identity, unix_ms())?;
            let mut idle = entry.ranges.try_idle()?.ok_or(CoreError::Conflict)?;
            let mut original = entry
                .context
                .lock()
                .map_err(|_| CoreError::StorageUnavailable)?;
            idle.bind_context(context)?;
            *original = context.clone();
        }
        entry.release_requested.store(false, Ordering::Release);
        Ok(())
    }
    pub(super) fn release_activity(&self, identity: &UnifiedTransferIdentity) {
        if let Ok(entry) = self.activity(identity) {
            entry.release_requested.store(true, Ordering::Release);
        }
        self.lifecycle.maintenance.note_returned_io();
    }
    fn drop_cached_upload(&self, identity: &UnifiedTransferIdentity) -> Result<(), CoreError> {
        let state = self.app.state::<DesktopTransferHostState>();
        let services = state
            .conversation_media_hosts
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?
            .values()
            .filter(|service| Arc::ptr_eq(&service.lifecycle, &self.lifecycle))
            .cloned()
            .collect::<Vec<_>>();
        for service in services {
            service
                .live_uploads
                .lock()
                .map_err(|_| CoreError::StorageUnavailable)?
                .retain(|_, (session, _)| session.task().descriptor.identity != *identity);
        }
        Ok(())
    }
    fn consume_observed_loss(
        &self,
        identity: &UnifiedTransferIdentity,
        now: u64,
    ) -> Result<(), CoreError> {
        let entry = match self.activity(identity) {
            Ok(entry) => entry,
            Err(CoreError::SourceUnavailable) => return Ok(()),
            Err(error) => return Err(error),
        };
        let Some(mut idle) = entry.ranges.try_idle()? else {
            return Ok(());
        };
        let Some(loss) = idle.pending_loss().cloned() else {
            return Ok(());
        };
        let _lease = self.lease(identity)?;
        let context = entry
            .context
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        let current = self
            .journal
            .canonical_task(identity)?
            .ok_or(CoreError::Conflict)?;
        self.binding(&current)?;
        if *context != loss.context
            || current.actor != loss.context.actor
            || current.descriptor != loss.descriptor
            || current.receiver_acceptance.is_some()
            || current.receipt.is_some()
            || current.terminal_reason.is_some()
            || !matches!(
                current.progress.state,
                UnifiedTransferState::Admitted
                    | UnifiedTransferState::Transferring
                    | UnifiedTransferState::Disconnected
            )
        {
            idle.discard_loss(loss.event_sequence);
            return Ok(());
        }
        match idle.consume_loss_after(&loss, || {
            self.journal.disconnect_canonical_task_after_range(
                identity,
                &loss.context,
                current.revision,
                loss.observed_at_unix_ms,
                now,
            )
        }) {
            Ok(_) => self.drop_cached_upload(identity),
            Err(CoreError::Conflict) => Ok(()),
            Err(error) => Err(error),
        }
    }
    pub(in crate::interconnect_runtime::transfer_host_runtime) fn maintenance_due(
        &self,
        now: u64,
    ) -> bool {
        self.lifecycle.maintenance.due_kind(now).is_some()
    }
    pub(in crate::interconnect_runtime::transfer_host_runtime) fn maintain_connections(
        &self,
        now: u64,
    ) -> Result<(), CoreError> {
        self.check_scope()?;
        let Some(turn) = self.lifecycle.maintenance.begin(now)? else {
            return Ok(());
        };
        let pending = self
            .lifecycle
            .entries
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?
            .iter()
            .filter(|(_, entry)| {
                entry.release_requested.load(Ordering::Acquire) || entry.ranges.has_pending_loss()
            })
            .map(|(id, entry)| (id.clone(), entry.clone()))
            .collect::<Vec<_>>();
        let split = turn.release_after.as_deref().map_or(0, |after| {
            pending.partition_point(|(id, _)| id.as_str() <= after)
        });
        let page = pending[split..]
            .iter()
            .chain(pending[..split].iter())
            .take(4)
            .cloned()
            .collect::<Vec<_>>();
        let after = page
            .last()
            .map(|(id, _)| id.clone())
            .or_else(|| turn.release_after.clone());
        let mut failure = None;
        for (_, entry) in &page {
            if let Err(error) = self.consume_observed_loss(&entry.descriptor.identity, now) {
                if error != CoreError::Conflict {
                    failure.get_or_insert(error);
                }
            }
            let task = self
                .journal
                .canonical_task(&entry.descriptor.identity)?
                .ok_or(CoreError::Conflict)?;
            if media_retirement_ready(&task) {
                if let Err(error) = self.retire_original(&task, now) {
                    if error != CoreError::Conflict {
                        failure.get_or_insert(error);
                    }
                }
            } else if entry.release_requested.load(Ordering::Acquire)
                && matches!(
                    task.progress.state,
                    UnifiedTransferState::Paused | UnifiedTransferState::Disconnected
                )
            {
                if let Some(_idle) = entry.ranges.try_idle()? {
                    self.drop_cached_upload(&task.descriptor.identity)?;
                    entry.release_requested.store(false, Ordering::Release);
                }
            }
        }
        let limit = lifecycle::MAINTENANCE_PAGE - page.len() as u32;
        let candidates = if turn.connections_due {
            self.journal
                .conversation_media_connection_candidates(turn.after, limit)?
        } else {
            Vec::new()
        };
        for task in &candidates {
            if !task.interruption_expired_at(now) && !media_retirement_ready(task) {
                continue;
            }
            if let Err(error) = self.retire_original(task, now) {
                if error != CoreError::Conflict {
                    failure.get_or_insert(error);
                }
            }
        }
        let pending = self
            .lifecycle
            .entries
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?
            .values()
            .any(|entry| {
                entry.release_requested.load(Ordering::Acquire) || entry.ranges.has_pending_loss()
            });
        turn.finish(
            &candidates,
            if turn.connections_due { limit } else { 0 },
            after,
            pending,
        )?;
        failure.map_or(Ok(()), Err)
    }
    fn retire_original(&self, expected: &CanonicalTransferTask, now: u64) -> Result<(), CoreError> {
        self.binding(expected)?;
        let mut lease = self.lease(&expected.descriptor.identity)?;
        lease.check_connection()?;
        let entry = match self.activity(&expected.descriptor.identity) {
            Ok(entry) => Some(entry),
            Err(CoreError::SourceUnavailable) => None,
            Err(error) => return Err(error),
        };
        let mut idle = entry
            .as_ref()
            .map(|entry| entry.ranges.try_idle()?.ok_or(CoreError::Conflict))
            .transpose()?;
        if let Some(idle) = &idle {
            idle.require_no_pending_loss()?;
        }
        let identity = self.app.state::<DesktopIdentityState>();
        let _native = identity
            .enter_interconnect_commit(&self.scope)
            .map_err(|_| CoreError::Revoked)?;
        let current = self
            .journal
            .canonical_task(&expected.descriptor.identity)?
            .ok_or(CoreError::Conflict)?;
        if current.revision != expected.revision
            || current.descriptor != expected.descriptor
            || current.actor != expected.actor
            || current.purpose != expected.purpose
            || current.staging_id != expected.staging_id
            || current.request_sha256 != expected.request_sha256
        {
            return Err(CoreError::Conflict);
        }
        let retired = if media_retirement_ready(&current) {
            current
        } else {
            self.journal.expire_disconnected_canonical_task(
                &current.descriptor.identity,
                &current.actor,
                current.revision,
                now,
            )?
        };
        if !media_retirement_ready(&retired) {
            return Err(CoreError::InvalidState);
        }
        if let Some(idle) = &mut idle {
            idle.retire();
        }
        self.drop_cached_upload(&retired.descriptor.identity)?;
        lease.check_connection()?;
        self.snapshots()?.retire_task_staging(&retired)?;
        lease.check_connection()?;
        self.journal.mark_canonical_cache_retired(
            &retired.descriptor.identity,
            retired.revision,
            now,
        )?;
        self.lifecycle
            .entries
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?
            .remove(&retired.descriptor.identity.transfer_id);
        Ok(())
    }
}

fn media_retirement_ready(task: &CanonicalTransferTask) -> bool {
    task.cache_retired_at_unix_ms.is_none() && task.conversation_media_staging_retirement_eligible()
}
