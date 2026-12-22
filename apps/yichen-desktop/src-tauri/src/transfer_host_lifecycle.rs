//! The existing host owner performs sparse bounded maintenance. No extra
//! thread, identity service, task queue, or file-path authority lives here.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::TryLockError;
use yichen_server::{ServerDeviceConnectionKey, ServerDeviceConnectionState, ServerDeviceConnectionObservation, WORKSPACE_DISCONNECT_GRACE_MS};

const MAINTENANCE_INTERVAL_MS: u64 = 60_000;
pub(super) const MAINTENANCE_PAGE: u32 = 8;
const RELEASE_PAGE: usize = MAINTENANCE_PAGE as usize / 2;

pub(super) struct MaintenanceState { inner: Mutex<MaintenanceCursor> }
struct MaintenanceCursor { next_due: u64, after: u64, release_after: Option<String>,
    found_in_cycle: bool, has_work: bool, urgent_release: bool, running: bool, generation: u64 }
impl Default for MaintenanceState {
    fn default() -> Self { Self { inner: Mutex::new(MaintenanceCursor {
        next_due: 0, after: 0, release_after: None, found_in_cycle: false, has_work: true,
        urgent_release: false, running: false, generation: 0,
    }) } }
}

pub(super) struct MaintenanceTurn<'a> { owner: &'a MaintenanceState, pub(super) after: u64,
    pub(super) release_after: Option<String>, generation: u64, pub(super) connections_due: bool }
pub(super) struct WakeMaintenance<'a>(&'a MaintenanceState);
impl Drop for WakeMaintenance<'_> { fn drop(&mut self) { self.0.note_work(); } }
impl MaintenanceState {
    pub(super) fn wake_after_intake(&self) -> WakeMaintenance<'_> { WakeMaintenance(self) }
    pub(super) fn note_work(&self) {
        if let Ok(mut state) = self.inner.lock() { state.has_work = true; state.generation = state.generation.wrapping_add(1); }
    }
    pub(super) fn note_observed_loss(&self) {
        // Called only for an explicit qualified transport fact or its actual
        // final callback tail. This short wake performs no IO or dispatch.
        self.note_returned_io();
    }
    pub(super) fn note_returned_io(&self) {
        if let Ok(mut state) = self.inner.lock() {
            state.has_work = true;
            state.generation = state.generation.wrapping_add(1);
            state.urgent_release = true;
        }
    }
    pub(super) fn due_kind(&self, now: u64) -> Option<bool> {
        let state = self.inner.try_lock().ok()?;
        if state.running || !state.has_work { return None; }
        if now >= state.next_due { Some(true) } else { state.urgent_release.then_some(false) }
    }
    #[cfg(test)]
    fn is_due(&self, now: u64) -> bool {
        self.due_kind(now).is_some()
    }
    pub(super) fn begin(&self, now: u64) -> Result<Option<MaintenanceTurn<'_>>, CoreError> {
        let mut state = match self.inner.try_lock() {
            Ok(state) => state, Err(TryLockError::WouldBlock) => return Ok(None),
            Err(_) => return Err(CoreError::StorageUnavailable),
        };
        if state.running || !state.has_work || (now < state.next_due && !state.urgent_release) { return Ok(None); }
        let connections_due = now >= state.next_due;
        state.running = true;
        state.urgent_release = false;
        if connections_due { state.next_due = now.saturating_add(MAINTENANCE_INTERVAL_MS); }
        Ok(Some(MaintenanceTurn { owner: self, after: state.after,
            release_after: state.release_after.clone(), generation: state.generation, connections_due }))
    }
}
impl MaintenanceTurn<'_> {
    pub(super) fn finish(&self, page: &[CanonicalTransferTask], requested: u32,
        release_after: Option<String>, pending_release: bool) -> Result<(), CoreError> {
        let mut state = self.owner.inner.lock().map_err(|_| CoreError::StorageUnavailable)?;
        state.release_after = release_after;
        state.urgent_release |= pending_release;
        if !self.connections_due {
            state.has_work |= pending_release || state.generation != self.generation;
            return Ok(());
        }
        state.found_in_cycle |= !page.is_empty();
        if page.len() < requested as usize {
            state.has_work = state.found_in_cycle || state.generation != self.generation || pending_release;
            state.found_in_cycle = false;
            state.after = 0;
        } else { state.after = page.last().ok_or(CoreError::InvalidState)?.accepted_sequence; }
        Ok(())
    }
}
impl Drop for MaintenanceTurn<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.owner.inner.lock() { state.running = false; }
    }
}

fn passive_loss_since(state: UnifiedTransferState, last_activity: u64,
    observation: ServerDeviceConnectionState, now: u64) -> Option<u64> {
    if !matches!(state, UnifiedTransferState::Queued | UnifiedTransferState::Admitted
        | UnifiedTransferState::Transferring | UnifiedTransferState::Disconnected) { return None; }
    let ServerDeviceConnectionState::Disconnected { since_unix_ms } = observation else { return None; };
    // Real bytes can be newer than keepalive. An old session's expiry or
    // another device is not a loss fact for this original task.
    let activity_grace_end = last_activity.checked_add(WORKSPACE_DISCONNECT_GRACE_MS)?;
    let first = since_unix_ms.max(activity_grace_end);
    (first < now).then_some(first)
}

struct ConnectionExpiryClaim<'lease, 'lock> {
    _operation: &'lease std::sync::MutexGuard<'lock, ()>,
    revision: u64,
}

enum ConnectionDecision<'lease, 'lock> {
    Reconnected(u64),
    Disconnected(u64),
    Expire(ConnectionExpiryClaim<'lease, 'lock>),
    Unchanged,
}

fn connection_decision<'lease, 'lock>(task: &CanonicalTransferTask,
    observation: ServerDeviceConnectionObservation, now: u64,
    operation: &'lease std::sync::MutexGuard<'lock, ()>) -> ConnectionDecision<'lease, 'lock> {
    if task.disconnected_at_unix_ms.is_some_and(|since| observation.last_success_at_unix_ms >= since) {
        return ConnectionDecision::Reconnected(observation.last_success_at_unix_ms);
    }
    if task.interruption_expired_at(now) {
        return ConnectionDecision::Expire(ConnectionExpiryClaim { _operation: operation, revision: task.revision });
    }
    passive_loss_since(task.progress.state, task.last_activity_at_unix_ms, observation.state, now)
        .map_or(ConnectionDecision::Unchanged, ConnectionDecision::Disconnected)
}

impl DesktopTransferHostState {
    pub(crate) fn schedule_existing_sources(&self, app: &AppHandle, now: u64) {
        let runtime = app.state::<DesktopInterconnectState>();
        let Ok(Some(activity)) = runtime.try_register_transfer_maintenance() else { return; };
        let (after, hosts) = {
            let after = match self.maintenance_after.try_lock() { Ok(after) => after, Err(_) => return };
            let hosts = match self.hosts.try_lock() { Ok(hosts) => hosts, Err(_) => return };
            (after.clone(), hosts.iter().map(|(key, host)| (key.clone(), Arc::clone(host))).collect::<Vec<_>>())
        };
        let mut ready = hosts.into_iter().filter(|(_, host)| host.maintenance_due(now))
            .map(|(key,host)|(key,ExistingMaintenanceSource::Server(host))).collect::<Vec<_>>();
        let personal=match self.personal_appearance_hosts.try_lock(){Ok(hosts)=>hosts.iter().map(|(key,host)|(key.clone(),host.clone())).collect::<Vec<_>>(),Err(_)=>return};
        ready.extend(personal.into_iter().filter(|(_,host)|host.maintenance_due(now))
            .map(|(key,host)|(format!("personal/{key}"),ExistingMaintenanceSource::PersonalAppearance(host))));
        let media=match self.conversation_media_hosts.try_lock(){Ok(hosts)=>hosts.iter().map(|(key,host)|(key.clone(),host.clone())).collect::<Vec<_>>(),Err(_)=>return};
        ready.extend(media.into_iter().filter(|(_,host)|host.maintenance_due(now))
            .map(|(key,host)|(format!("conversation-media/{key}"),ExistingMaintenanceSource::ConversationMedia(host))));
        ready.sort_by(|left,right|left.0.cmp(&right.0));
        let Some((key, host)) = rotating_page(&ready, after.as_deref(), 1).pop() else { return; };
        {
            let mut after = match self.maintenance_after.try_lock() { Ok(after) => after, Err(_) => return };
            *after = Some(key);
        }
        // Dispatch never waits for PG/native work. The original owner keeps
        // its single slot and actual thread until the normal reaper joins it.
        let _ = runtime.try_spawn_transfer_maintenance(activity, move || {let now=unix_ms();match host {
            ExistingMaintenanceSource::Server(host)=>{let _=host.maintain_connections(now);},
            ExistingMaintenanceSource::PersonalAppearance(host)=>{let _=host.maintain_connections(now);},
            ExistingMaintenanceSource::ConversationMedia(host)=>{let _=host.maintain_connections(now);},
        }});
    }
}

#[derive(Clone)]
enum ExistingMaintenanceSource {Server(Arc<HostTransferRuntime>),PersonalAppearance(Arc<PersonalAppearanceTransferService>),ConversationMedia(Arc<ConversationMediaTransferService>)}

fn rotating_page<T: Clone>(entries: &[(String, T)], after: Option<&str>, limit: usize) -> Vec<(String, T)> {
    let split = after.map_or(0, |after| entries.partition_point(|(key, _)| key.as_str() <= after));
    entries[split..].iter().chain(entries[..split].iter()).take(limit).cloned().collect()
}

fn returned_release_ready(handle: &HostedTaskHandle) -> bool {
    if !handle.release_requested.load(std::sync::atomic::Ordering::Acquire)
        && !handle.ranges.has_pending_loss() { return false; }
    let Ok(Some(_idle)) = handle.ranges.try_idle() else { return false; };
    handle.try_lock().is_ok_and(|hosted| !hosted.finish_running && match &hosted.io {
        HostedIo::Upload { session, .. } => !hosted.retains_completed_userdata_input(session.task(), unix_ms()),
        _ => true,
    })
}

impl HostTransferRuntime {
    fn maintenance_due(&self, now: u64) -> bool {
        if !self.database_binding_is_current() { return false; }
        match self.maintenance.due_kind(now) {
            None => false,
            Some(true) => true,
            Some(false) => self.tasks.try_snapshot().is_ok_and(|tasks|
                tasks.is_some_and(|tasks| tasks.iter().any(|(_, handle)| returned_release_ready(handle)))),
        }
    }
    #[cfg(test)]
    pub(in crate::interconnect_runtime) fn fixture_maintain_connections(&self, now: u64) -> Result<(), CoreError> {
        self.maintenance.note_observed_loss();
        self.maintain_connections(now)
    }
    #[cfg(test)]
    pub(in crate::interconnect_runtime) fn fixture_task_idle(&self, identity: &UnifiedTransferIdentity) -> Result<bool, CoreError> {
        let handle = self.handle(identity)?;
        let idle = handle.ranges.try_idle()?.is_some();
        Ok(idle)
    }
    #[cfg(test)]
    pub(in crate::interconnect_runtime) fn fixture_task_io_snapshot(&self, identity: &UnifiedTransferIdentity) -> Result<serde_json::Value, CoreError> {
        let handle = match self.handle(identity) {
            Ok(handle) => handle,
            Err(CoreError::SourceUnavailable) => return Ok(serde_json::json!({ "handle_present": false })),
            Err(error) => return Err(error),
        };
        let idle = handle.ranges.try_idle()?;
        let (finish_running, held_io) = match handle.try_lock() {
            Ok(hosted) => (Some(hosted.finish_running), Some(hosted.io.is_held())),
            Err(TryLockError::WouldBlock) => (None, None),
            Err(_) => return Err(CoreError::StorageUnavailable),
        };
        Ok(serde_json::json!({ "handle_present": true, "range_idle": idle.is_some(),
            "finish_running": finish_running, "held_io": held_io,
            "release_requested": handle.release_requested.load(std::sync::atomic::Ordering::Acquire) }))
    }
    fn maintain_connections(&self, now: u64) -> Result<(), CoreError> {
        self.check_scope()?;
        let Some(turn) = self.maintenance.begin(now)? else { return Ok(()); };
        let pending = self.tasks.snapshot()?.into_iter().filter(|(_, handle)|
            handle.release_requested.load(std::sync::atomic::Ordering::Acquire) || handle.ranges.has_pending_loss())
            .collect::<Vec<_>>();
        let pending_release = rotating_page(&pending, turn.release_after.as_deref(), RELEASE_PAGE);
        let release_after = pending_release.last().map(|(key, _)| key.clone()).or_else(|| turn.release_after.clone());
        let connection_page = MAINTENANCE_PAGE - pending_release.len() as u32;
        for (_, handle) in pending_release {
            if handle.ranges.has_pending_loss() {
                self.maintain_observed_range_loss(&handle, now)?;
                continue;
            }
            let identity = match handle.try_lock() {
                Ok(hosted) if !hosted.finish_running => hosted.identity.clone(),
                Ok(_) | Err(TryLockError::WouldBlock) => continue,
                Err(_) => return Err(CoreError::StorageUnavailable),
            };
            let Some(_idle) = handle.ranges.try_idle()? else { continue; };
            // release_idle_task_io acquires this boundary itself, never a
            // snapshot of zero; drop the exploratory guard before invoking it.
            drop(_idle);
            let task = self.journal.canonical_task(&identity)?.ok_or(CoreError::Conflict)?;
            self.release_idle_task_io(&task)?;
        }
        if !turn.connections_due {
            self.reap_terminal_handles()?;
            let still_pending = self.tasks.snapshot()?.iter().any(|(_, handle)|
                handle.release_requested.load(std::sync::atomic::Ordering::Acquire) || handle.ranges.has_pending_loss());
            turn.finish(&[], 0, release_after, still_pending)?;
            return Ok(());
        }
        let candidates = self.journal.canonical_connection_candidates(&self.source_id, turn.after, connection_page)?;
        // A durable terminal expiry is no longer a reconnection candidate.
        // Ordinary due clocks still need current same-device success evidence
        // before their original CAS; session expiry alone is not disconnection.
        for task in &candidates {
            if retirement::retirement_pending(task) {
                // Conflict/unknown cleanup remains in this bounded due page;
                // it cannot block another task's connection observation.
                let _ = self.retire_expired_cache(task, now);
            }
        }
        let host = self.host()?;
        let mut keys = BTreeSet::new();
        for task in &candidates {
            if retirement::retirement_pending(task) { continue; }
            if task.disconnected_at_unix_ms.is_none()
                && yichen_server::workspace_connection_is_live(task.last_activity_at_unix_ms, now) { continue; }
            if let TransferActor::ServerMember { member_id, device_id } = &task.actor {
                keys.insert(ServerDeviceConnectionKey { workspace_id: self.source_id.clone(), member_id: member_id.clone(), device_id: device_id.clone() });
            }
        }
        let mut first_error = None;
        let observations = if keys.is_empty() { BTreeMap::new() } else {
            let keys = keys.into_iter().collect::<Vec<_>>();
            match host.session_store.device_connection_observations(&keys, now) {
                Ok(observations) => observations,
                Err(_) => {
                    first_error = Some(CoreError::SourceUnavailable);
                    let mut observations = BTreeMap::new();
                    // A missing/corrupt device must not permanently hide the
                    // other originals in this same finite candidate page.
                    for key in keys {
                        if let Ok(one) = host.session_store.device_connection_observations(std::slice::from_ref(&key), now) {
                            observations.extend(one);
                        }
                    }
                    observations
                },
            }
        };
        for task in &candidates {
            if retirement::retirement_pending(task) { continue; }
            let TransferActor::ServerMember { member_id, device_id } = &task.actor else { continue; };
            let key = ServerDeviceConnectionKey { workspace_id: self.source_id.clone(), member_id: member_id.clone(), device_id: device_id.clone() };
            let Some(observation) = observations.get(&key) else { continue; };
            let success_after_loss = task.disconnected_at_unix_ms
                .is_some_and(|since| observation.last_success_at_unix_ms >= since);
            let first = passive_loss_since(task.progress.state, task.last_activity_at_unix_ms, observation.state, now);
            if !success_after_loss && first.is_none() && !task.interruption_expired_at(now) { continue; }
            if let Err(error) = self.maintain_task_connection(task, *observation, now) {
                first_error.get_or_insert(error);
            }
        }
        self.reap_terminal_handles()?;
        let still_pending = self.tasks.snapshot()?.iter().any(|(_, handle)|
            handle.release_requested.load(std::sync::atomic::Ordering::Acquire) || handle.ranges.has_pending_loss());
        turn.finish(&candidates, connection_page, release_after, still_pending)?;
        first_error.map_or(Ok(()), Err)
    }

    fn maintain_observed_range_loss(&self, handle: &HostedTaskHandle, now: u64) -> Result<(), CoreError> {
        let Some(mut idle) = handle.ranges.try_idle()? else { return Ok(()); };
        let Some(loss) = idle.pending_loss().cloned() else { return Ok(()); };
        let mut hosted = match handle.try_lock() {
            Ok(hosted) if !hosted.finish_running => hosted,
            Ok(_) | Err(TryLockError::WouldBlock) => return Ok(()),
            Err(_) => return Err(CoreError::StorageUnavailable),
        };
        let current = self.journal.canonical_task(&hosted.identity)?.ok_or(CoreError::Conflict)?;
        // A different context cannot borrow this observation. Manual pause,
        // acceptance, commit/unknown and terminal facts are never disconnected.
        if hosted.context != loss.context || current.actor != loss.context.actor
            || current.descriptor != loss.descriptor || current.receiver_acceptance.is_some()
            || current.receipt.is_some() || current.terminal_reason.is_some()
            || !matches!(current.progress.state, UnifiedTransferState::Admitted
                | UnifiedTransferState::Transferring | UnifiedTransferState::Disconnected) {
            idle.discard_loss(loss.event_sequence);
            return Ok(());
        }
        let updated = match idle.consume_loss_after(&loss, || self.journal.disconnect_canonical_task_after_range(
            &current.descriptor.identity, &loss.context, current.revision, loss.observed_at_unix_ms, now)) {
            Ok(updated) => updated,
            Err(CoreError::Conflict) => return Ok(()),
            Err(error) => return Err(error),
        };
        // Idle and Hosted remain held from snapshot through the original CAS
        // and consume. Unknown/failed CAS leaves both hint and live IO intact.
        release_returned_io(&mut hosted);
        handle.release_requested.store(false, std::sync::atomic::Ordering::Release);
        if updated.terminal_reason.is_some() { idle.retire(); }
        Ok(())
    }

    fn maintain_task_connection(&self, task: &CanonicalTransferTask, observation: ServerDeviceConnectionObservation, now: u64)
        -> Result<(), CoreError> {
        // This is the same original operation serial used by cold Resume and
        // rebind. Try-only acquisition cannot make maintenance a pending queue.
        let reservation = self.reserve_intake(&task.descriptor.identity, &task.actor, &task.request_sha256)?;
        let Some(operation) = reservation.try_lock()? else { return Ok(()); };
        let handle = match self.handle(&task.descriptor.identity) {
            Ok(handle) => Some(handle),
            Err(CoreError::SourceUnavailable) => None,
            Err(error) => return Err(error),
        };
        let mut idle = match handle.as_ref() {
            Some(handle) => match handle.ranges.try_idle()? { Some(idle) => Some(idle), None => return Ok(()) },
            None => None,
        };
        let mut hosted = match handle.as_ref() {
            Some(handle) => match handle.try_lock() {
                Ok(hosted) if !hosted.finish_running => Some(hosted),
                Ok(_) | Err(TryLockError::WouldBlock) => return Ok(()),
                Err(_) => return Err(CoreError::StorageUnavailable),
            }, None => None,
        };
        let current = self.journal.canonical_task(&task.descriptor.identity)?.ok_or(CoreError::Conflict)?;
        if current.revision != task.revision || current.actor != task.actor || current.descriptor != task.descriptor
            || current.request_sha256 != task.request_sha256 || current.staging_id != task.staging_id {
            return Ok(());
        }
        let decision = if current.interruption_expired_at(now) {
            let TransferActor::ServerMember { member_id, device_id } = &current.actor else { return Ok(()); };
            let key = ServerDeviceConnectionKey { workspace_id: self.source_id.clone(), member_id: member_id.clone(), device_id: device_id.clone() };
            // Success publication and this lease-bound claim share the original
            // session-owner mutex. The real intake/idle/Hosted guards remain
            // held after it is released, through the row CAS. No CAS or native
            // IO runs inside the successful-source callback.
            self.host()?.session_store.with_device_connection_observation(&key, now,
                |fresh| connection_decision(&current, fresh, now, &operation))
                .map_err(|_| CoreError::SourceUnavailable)?
        } else { connection_decision(&current, observation, now, &operation) };
        let result = match decision {
            ConnectionDecision::Reconnected(at) => self.journal.record_canonical_connection_success(
                &current.descriptor.identity, &current.actor, current.revision, at, now),
            ConnectionDecision::Disconnected(first) => self.journal.disconnect_canonical_task(
                &current.descriptor.identity, &current.actor, current.revision, first, now),
            ConnectionDecision::Expire(claim) => self.journal.expire_disconnected_canonical_task(
                &current.descriptor.identity, &current.actor, claim.revision, now),
            ConnectionDecision::Unchanged => return Ok(()),
        };
        let updated = match result { Ok(updated) => updated, Err(CoreError::Conflict) => return Ok(()), Err(error) => return Err(error) };
        if updated.terminal_reason.is_some() && let Some(idle) = &mut idle { idle.retire(); }
        if let Some(hosted) = &mut hosted { release_returned_io(hosted); }
        drop(hosted);
        drop(idle);
        if retirement::retirement_pending(&updated) { let _ = self.retire_expired_cache(&updated, now); }
        Ok(())
    }

    pub(super) fn release_idle_task_io(&self, task: &CanonicalTransferTask) -> Result<(), CoreError> {
        let Ok(handle) = self.handle(&task.descriptor.identity) else { return Ok(()); };
        let Some(mut idle) = handle.ranges.try_idle()? else { return Ok(()); };
        let mut hosted = match handle.try_lock() {
            Ok(hosted) if !hosted.finish_running => hosted,
            Ok(_) | Err(TryLockError::WouldBlock) => return Ok(()),
            Err(_) => return Err(CoreError::StorageUnavailable),
        };
        let current = self.journal.canonical_task(&task.descriptor.identity)?.ok_or(CoreError::Conflict)?;
        if current.revision != task.revision || current.progress != task.progress { return Ok(()); }
        if terminal(current.progress.state) {
            if hosted.retains_completed_userdata_input(&current, unix_ms()) {
                return Ok(());
            }
            idle.retire();
            release_returned_io(&mut hosted);
            handle.release_requested.store(false, std::sync::atomic::Ordering::Release);
            return Ok(());
        }
        if current.receiver_acceptance.is_some() || current.receipt.is_some() {
            handle.release_requested.store(false, std::sync::atomic::Ordering::Release);
            return Ok(());
        }
        if !matches!(current.progress.state, UnifiedTransferState::Paused | UnifiedTransferState::Disconnected
            | UnifiedTransferState::Cancelled | UnifiedTransferState::Failed) {
            handle.release_requested.store(false, std::sync::atomic::Ordering::Release);
            return Ok(());
        }
        release_returned_io(&mut hosted);
        handle.release_requested.store(false, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    pub(super) fn reopen_appearance_source(&self, session: &ServerSessionEstablished, task: &CanonicalTransferTask,
        binding: &DomainBinding, now: u64) -> Result<Box<dyn TransferSource + Send>, CoreError> {
        self.domain_authorize(&self.transfer_context(session)?, &task.descriptor, binding, AuthorizationPoint::Resume)?;
        if let DomainBinding::PersonalAppearance {binding,source}=binding{
            source.check_checkpoint(&task.descriptor,&self.transfer_context(session)?,&task.request_sha256,binding)?;
            let bytes=source.source(binding)?;
            if bytes.describe()?!=(SourceSnapshot {object:task.descriptor.source.clone(),total_bytes:task.descriptor.total_bytes}){return Err(CoreError::Conflict);}
            return Ok(bytes);
        }
        let DomainBinding::Appearance { member, version, asset, owner_member } = binding else { return Err(CoreError::Conflict); };
        let cache = crate::server_pixel_room_appearance::cache_for_profile(&self.scope.profile)
            .map_err(|_| CoreError::StorageUnavailable)?;
        let proof = cache.lookup_appearance_source_checkpoint(&task.descriptor, &task.actor, &task.request_sha256,
            &self.scope.native.device_id, &self.scope.native.personal_workspace_id)?;
        if &proof.member != member || &proof.version != version || &proof.asset.asset_id != asset
            || &proof.owner_member != owner_member { return Err(CoreError::Conflict); }
        let host = self.host()?;
        let remote = RemoteCapabilitySession::from_established(session, &self.source_id, &session.session_id)
            .map_err(|_| CoreError::AuthorizationDenied)?;
        let (appearance, manifest, person, owner) = host.capability_adapters.transfer_appearance_host(&remote, member, version, false, now)
            .map_err(|_| CoreError::AuthorizationDenied)?;
        if &owner != owner_member || manifest.asset(asset).map_err(|_| CoreError::Conflict)? != &proof.asset {
            return Err(CoreError::Conflict);
        }
        appearance.transfer_asset_source(&self.source_id, member, &person, owner_member, version, asset, task.descriptor.source.clone())
    }
}

pub(super) fn release_returned_io(hosted: &mut HostedTask) {
    match &mut hosted.io {
        HostedIo::FileDownload(download) => { download.source.take(); }
        HostedIo::AppearanceDownload(source) => { source.take(); }
        HostedIo::UserDataDownload(source) => { source.take(); }
        HostedIo::Upload { .. } => { hosted.io = HostedIo::UploadUnavailable; hosted.restore_required = true; }
        HostedIo::LocalFileMove(_) => { hosted.io = HostedIo::LocalFileMoveUnavailable; hosted.restore_required = true; }
        HostedIo::UploadUnavailable | HostedIo::LocalFileMoveUnavailable => {}
    }
}

pub(super) fn release_unissued_ticket_io(handle: &HostedTaskHandle,
    identity: &UnifiedTransferIdentity, context: &AuthenticatedTransferContext) -> bool {
    let Ok(Some(_idle)) = handle.ranges.try_idle() else { return false; };
    let Ok(mut hosted) = handle.try_lock() else { return false; };
    if hosted.finish_running || &hosted.identity != identity || &hosted.context != context {
        return false;
    }
    // This drops only capabilities. Durable preparation/checkpoint, stage
    // bytes and original journal admission are outside this RAM handle.
    release_returned_io(&mut hosted);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held_read_fixture() -> HostedTaskHandle {
        let context = AuthenticatedTransferContext { source_id: "source".into(),
            actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
            session_binding: "session".into(), connection_epoch: 1 };
        let identity = UnifiedTransferIdentity { protocol_version: 1, source_id: "source".into(),
            transfer_id: "task".into(), idempotency_key: "operation".into() };
        let source = DeclaredUploadSource(SourceSnapshot { object: TransferObjectRef {
            domain: "system.local_file_manager".into(), object_id: "source".into(), version: "1".into(),
            binding_generation: 1 }, total_bytes: 0 });
        HostedTaskHandle::new(HostedTask { identity, context, binding: DomainBinding::File,
            io: HostedIo::AppearanceDownload(Some(Box::new(source))), restore_required: false, finish_running: false },
            &Arc::new(MaintenanceState::default()))
    }

    #[test]
    fn cold_upload_recovery_requires_absent_live_io_not_only_a_cleared_worker_flag() {
        let handle = held_read_fixture();
        let mut calls = 0;
        assert_eq!(with_cold_upload_io(Some(&handle), || { calls += 1; Ok(Some(1)) }).unwrap(), None);
        assert_eq!(calls, 0, "an idle worker flag does not release owned IO");
        let locked = handle.lock().unwrap();
        assert_eq!(with_cold_upload_io(Some(&handle), || { calls += 1; Ok(Some(1)) }).unwrap(), None);
        assert_eq!(calls, 0, "a busy task cannot block Query or trigger cold native work");
        drop(locked);
        release_returned_io(&mut handle.lock().unwrap());
        assert_eq!(with_cold_upload_io(Some(&handle), || { calls += 1; Ok(Some(1)) }).unwrap(), Some(1));
        assert_eq!(calls, 1, "the ownership test cannot permanently disable genuine cold recovery");
        assert_eq!(with_cold_upload_io(None, || Ok(Some(2))).unwrap(), Some(2));
    }

    #[test]
    fn cold_upload_recovery_preserves_real_open_failure_and_excludes_an_active_range() {
        let handle = Arc::new(held_read_fixture());
        release_returned_io(&mut handle.lock().unwrap());
        let range = handle.ranges.register().unwrap();
        assert_eq!(with_cold_upload_io(Some(&handle), || panic!("active IO cannot be cold-opened")).unwrap(), None::<()>);
        drop(range);
        assert_eq!(with_cold_upload_io::<()>(Some(&handle), || Err(CoreError::Conflict)), Err(CoreError::Conflict),
            "proxy Drop is never substituted for actual native open evidence");
        let counter = handle.ranges.try_idle().unwrap().unwrap();
        assert_eq!(with_cold_upload_io(Some(&handle), || panic!("retirement owns the same boundary")).unwrap(), None::<()>);
        drop(counter);
    }

    #[test]
    fn unissued_ticket_release_is_try_only_and_keeps_original_admission_binding() {
        let context = AuthenticatedTransferContext { source_id: "source".into(),
            actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
            session_binding: "session".into(), connection_epoch: 1 };
        let identity = UnifiedTransferIdentity { protocol_version: 1, source_id: "source".into(),
            transfer_id: "task".into(), idempotency_key: "operation".into() };
        let source = DeclaredUploadSource(SourceSnapshot { object: TransferObjectRef {
            domain: "system.local_file_manager".into(), object_id: "source".into(), version: "1".into(), binding_generation: 1 },
            total_bytes: 4 });
        let maintenance = Arc::new(MaintenanceState::default());
        let handle = HostedTaskHandle::new(HostedTask { identity: identity.clone(), context: context.clone(),
            binding: DomainBinding::File, io: HostedIo::AppearanceDownload(Some(Box::new(source))),
            restore_required: false, finish_running: false }, &maintenance);
        let active = handle.ranges.register().unwrap();
        assert!(!release_unissued_ticket_io(&handle, &identity, &context));
        drop(active);
        let held = handle.lock().unwrap();
        assert!(!release_unissued_ticket_io(&handle, &identity, &context), "no wait for a held task lock");
        drop(held);
        handle.lock().unwrap().finish_running = true;
        assert!(!release_unissued_ticket_io(&handle, &identity, &context));
        handle.lock().unwrap().finish_running = false;
        let mut foreign = context.clone();
        foreign.session_binding = "foreign-session".into();
        assert!(!release_unissued_ticket_io(&handle, &identity, &foreign));
        assert!(handle.lock().unwrap().io.is_held());
        assert!(release_unissued_ticket_io(&handle, &identity, &context));
        let original = handle.lock().unwrap();
        assert_eq!(original.identity, identity);
        assert_eq!(original.context, context);
        assert!(matches!(original.binding, DomainBinding::File));
        assert!(!original.io.is_held());
        assert!(!original.finish_running);
        assert!(!handle.ranges.is_retired().unwrap(), "cap release does not invent a terminal task");
        assert!(!handle.release_requested.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn actual_task_activity_has_its_own_grace_and_connection_is_not_task_recovery() {
        let observed = ServerDeviceConnectionState::Disconnected { since_unix_ms: 10 + WORKSPACE_DISCONNECT_GRACE_MS };
        let boundary = 100 + WORKSPACE_DISCONNECT_GRACE_MS;
        assert_eq!(passive_loss_since(UnifiedTransferState::Transferring, 100, observed, boundary), None);
        assert_eq!(passive_loss_since(UnifiedTransferState::Transferring, 100, observed, boundary + 1), Some(boundary));
        assert_eq!(passive_loss_since(UnifiedTransferState::Transferring, 200, observed, boundary + 1), None);
        assert_eq!(passive_loss_since(UnifiedTransferState::Disconnected, 100, observed, boundary + 1), Some(boundary),
            "after genuine success cleared the old clock, a later real loss can start its own window");
        for state in [UnifiedTransferState::Paused,
            UnifiedTransferState::Committing, UnifiedTransferState::EffectUncertain] {
            assert_eq!(passive_loss_since(state, 1, observed, boundary + 1), None);
        }
        for observation in [ServerDeviceConnectionState::Connected, ServerDeviceConnectionState::Ineligible] {
            assert_eq!(passive_loss_since(UnifiedTransferState::Admitted, 1, observation, boundary + 1), None);
        }
    }

    fn disconnected_task() -> CanonicalTransferTask {
        CanonicalTransferTask {
            descriptor: UnifiedTransferDescriptor {
                identity: UnifiedTransferIdentity { protocol_version: 1, source_id: "source".into(), transfer_id: "task".into(), idempotency_key: "operation".into() },
                direction: TransferDirection::Download,
                source: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "source".into(), version: "1".into(), binding_generation: 1 },
                sink: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "sink".into(), version: "1".into(), binding_generation: 1 },
                total_bytes: 4, chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None,
            }, actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
            request_sha256: "a".repeat(64), purpose: None, receiver_intent: None, receiver_acceptance: None,
            staging_id: "stage".into(), expires_at_unix_ms: 24 * 60 * 60 * 1_000,
            progress: yichen_transfer::core::TransferSessionProgress { state: UnifiedTransferState::Disconnected,
                verified_bytes: 0, verified_chunk_count: 0, verified_sha256: None },
            visibility: yichen_transfer::TaskVisibility::Shared, display_name: None,
            accepted_sequence: 1, revision: 2, sent_bytes: 2, receipt: None, userdata_finalization: None,
            created_at_unix_ms: 1, updated_at_unix_ms: 10, disconnected_at_unix_ms: Some(10),
            terminal_reason: None, cache_retired_at_unix_ms: None, last_activity_at_unix_ms: 2,
        }
    }

    #[test]
    fn true_success_precedes_expiry_but_an_unexpired_old_session_is_not_a_new_success() {
        let task = disconnected_task();
        let now = 10 + yichen_transfer::core::DISCONNECTION_RETENTION_MS;
        let registry = Arc::new(intake::HostTaskRegistry::default());
        let reservation = registry.reserve("source-operation", "task", &task.request_sha256).unwrap();
        let operation = reservation.try_lock().unwrap().unwrap();
        for state in [ServerDeviceConnectionState::Connected,
            ServerDeviceConnectionState::Disconnected { since_unix_ms: 11 + WORKSPACE_DISCONNECT_GRACE_MS }] {
            let observed = ServerDeviceConnectionObservation { state, last_success_at_unix_ms: 11 };
            assert!(matches!(connection_decision(&task, observed, now, &operation), ConnectionDecision::Reconnected(11)),
                "same-device real success cancels the old continuous-loss clock, not the bytes or task state");
        }
        let stale = ServerDeviceConnectionObservation { state: ServerDeviceConnectionState::Connected, last_success_at_unix_ms: 9 };
        let claim = match connection_decision(&task, stale, now, &operation) {
            ConnectionDecision::Expire(claim) => claim,
            _ => panic!("an unexpired session is not proof of a success after this loss"),
        };
        assert_eq!(claim.revision, task.revision);
        let later = ServerDeviceConnectionObservation { last_success_at_unix_ms: now, ..stale };
        assert!(matches!(connection_decision(&task, later, now, &operation), ConnectionDecision::Reconnected(_)));
        assert_eq!(claim.revision, task.revision, "a later publication cannot mutate the lease-bound earlier claim");
        assert_eq!(task.progress.state, UnifiedTransferState::Disconnected);
        assert_eq!(task.sent_bytes, 2);
        assert_eq!(task.progress.verified_bytes, 0);
    }

    #[test]
    fn expiry_uses_original_try_serial_idle_hosted_gates_and_failed_cas_does_not_retire_them() {
        let task = disconnected_task();
        let registry = Arc::new(intake::HostTaskRegistry::default());
        let reservation = registry.reserve("source-operation", "task", &task.request_sha256).unwrap();
        let cold_resume = registry.reserve("source-operation", "task", &task.request_sha256).unwrap();
        let cold = cold_resume.try_lock().unwrap().unwrap();
        assert!(reservation.try_lock().unwrap().is_none(), "cold Resume owns the same serial; maintenance never waits");
        drop(cold);
        let handle = Arc::new(held_read_fixture());
        let active = handle.ranges.register().unwrap();
        let operation = reservation.try_lock().unwrap().unwrap();
        assert!(handle.ranges.try_idle().unwrap().is_none(), "no claim while a real range is active");
        drop(operation); drop(active);
        let operation = reservation.try_lock().unwrap().unwrap();
        let idle = handle.ranges.try_idle().unwrap().unwrap();
        let hosted = handle.try_lock().unwrap();
        assert!(matches!(handle.try_lock(), Err(TryLockError::WouldBlock)), "the original Hosted gate is genuinely held");
        let observation = ServerDeviceConnectionObservation { state: ServerDeviceConnectionState::Disconnected { since_unix_ms: 10 },
            last_success_at_unix_ms: 9 };
        let claim = match connection_decision(&task, observation, 10 + yichen_transfer::core::DISCONNECTION_RETENTION_MS, &operation) {
            ConnectionDecision::Expire(claim) => claim,
            _ => panic!("a full original loss window is eligible only with the gates held"),
        };
        assert_eq!(claim.revision, task.revision);
        assert!(cold_resume.try_lock().unwrap().is_none(), "claim excludes same-op cold recovery through the later CAS");
        assert!(hosted.io.is_held(), "a RAM claim alone never releases or deletes owned bytes");
        // A rejected CAS drops these guards without invoking idle.retire or
        // native cleanup. The original PG regression exercises that real CAS.
        drop(claim); drop(hosted); drop(idle); drop(operation);
        assert!(!handle.ranges.is_retired().unwrap());
        assert!(handle.lock().unwrap().io.is_held());
        let resumed = cold_resume.try_lock().unwrap().unwrap();
        let range = handle.ranges.register().unwrap();
        drop(range); drop(resumed);
    }

    #[test]
    fn empty_source_has_no_repeated_scan_and_cancelled_turn_does_not_lock_maintenance() {
        let state = MaintenanceState::default();
        let first = state.begin(1).unwrap().unwrap();
        assert!(state.begin(1).unwrap().is_none());
        first.finish(&[], MAINTENANCE_PAGE, None, false).unwrap(); drop(first);
        assert!(state.begin(MAINTENANCE_INTERVAL_MS + 2).unwrap().is_none());
        state.note_work();
        let next = state.begin(MAINTENANCE_INTERVAL_MS + 2).unwrap().unwrap();
        drop(next);
        assert!(state.begin(2 * MAINTENANCE_INTERVAL_MS + 3).unwrap().is_some());
    }

    #[test]
    fn late_intake_wake_is_not_lost_by_an_empty_maintenance_snapshot() {
        let state = MaintenanceState::default();
        let first = state.begin(1).unwrap().unwrap();
        state.note_work(); first.finish(&[], MAINTENANCE_PAGE, None, false).unwrap(); drop(first);
        assert!(state.begin(MAINTENANCE_INTERVAL_MS + 2).unwrap().is_some());
    }

    #[test]
    fn actual_final_range_tail_wakes_a_previously_busy_transport_observation() {
        let context = AuthenticatedTransferContext { source_id: "source".into(),
            actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
            session_binding: "session".into(), connection_epoch: 1 };
        let descriptor = UnifiedTransferDescriptor {
            identity: UnifiedTransferIdentity { protocol_version: 1, source_id: "source".into(), transfer_id: "task".into(), idempotency_key: "operation".into() },
            direction: TransferDirection::Download,
            source: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "source".into(), version: "1".into(), binding_generation: 1 },
            sink: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "sink".into(), version: "1".into(), binding_generation: 1 },
            total_bytes: 4, chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None,
        };
        context.validate().unwrap(); descriptor.validate().unwrap();
        let state = Arc::new(MaintenanceState::default());
        let counter = Arc::new(activity::TaskRangeCounter::for_context(&context, &state));
        let range = Arc::new(counter.register().unwrap());
        let actual_tail = range.clone();
        let epoch = counter.observer_epoch(&context).unwrap();
        let loss = yichen_interconnect::binary_data::BinaryRangeTransportEvent::observe_at(
            UNIX_EPOCH + Duration::from_millis(1)).unwrap();
        assert!(counter.note_interruption(epoch, &context, &descriptor, loss));
        let busy = state.begin(2).unwrap().unwrap();
        assert!(counter.try_idle().unwrap().is_none());
        busy.finish(&[], MAINTENANCE_PAGE, None, true).unwrap(); drop(busy);
        drop(range);
        assert!(counter.try_idle().unwrap().is_none(), "an urgent hint does not pretend the real tail ended");
        drop(actual_tail);
        assert!(state.is_due(3), "actual-idle releases the same finite maintenance turn");
        assert!(counter.try_idle().unwrap().unwrap().pending_loss().is_some());
    }

    #[test]
    fn urgent_release_waits_for_actual_idle_and_keeps_connection_scans_sparse() {
        let state = Arc::new(MaintenanceState::default());
        let first = state.begin(1).unwrap().unwrap();
        assert!(first.connections_due);
        first.finish(&[], MAINTENANCE_PAGE, None, false).unwrap(); drop(first);
        let context = AuthenticatedTransferContext { source_id: "source".into(),
            actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
            session_binding: "session".into(), connection_epoch: 1 };
        let identity = UnifiedTransferIdentity { protocol_version: 1, source_id: "source".into(),
            transfer_id: "task".into(), idempotency_key: "operation".into() };
        let source = DeclaredUploadSource(SourceSnapshot { object: TransferObjectRef {
            domain: "system.local_file_manager".into(), object_id: "source".into(), version: "1".into(), binding_generation: 1 },
            total_bytes: 4 });
        let handle = HostedTaskHandle::new(HostedTask { identity, context, binding: DomainBinding::File,
            io: HostedIo::AppearanceDownload(Some(Box::new(source))), restore_required: false, finish_running: false }, &state);
        let active = handle.ranges.register().unwrap();
        assert!(handle.request_terminal_release());
        state.note_returned_io();
        assert!(!handle.request_terminal_release(), "repeated terminal Query coalesces the original release hint");
        assert!(!returned_release_ready(&handle), "no maintenance worker starts before the actual range tail returns");
        drop(active);
        handle.lock().unwrap().finish_running = true;
        assert!(!returned_release_ready(&handle), "a live verification lease still blocks release");
        handle.lock().unwrap().finish_running = false;
        assert!(returned_release_ready(&handle));
        let release = state.begin(2).unwrap().unwrap();
        assert!(!release.connections_due, "an urgent release does not scan liveness/PG candidates");
        state.note_returned_io();
        release.finish(&[], 0, None, false).unwrap(); drop(release);
        assert!(state.is_due(3), "a later urgent event survives the old maintenance pass");
        let last = state.begin(3).unwrap().unwrap();
        assert!(!last.connections_due);
        release_returned_io(&mut handle.lock().unwrap());
        handle.release_requested.store(false, std::sync::atomic::Ordering::Release);
        assert!(!handle.request_terminal_release(), "released IO cannot wake maintenance on every Query");
        last.finish(&[], 0, None, false).unwrap(); drop(last);
        assert!(!state.is_due(4));
        assert!(state.begin(MAINTENANCE_INTERVAL_MS + 1).unwrap().unwrap().connections_due);
    }

    #[test]
    fn blocked_release_hints_rotate_without_starving_the_ninth_or_exceeding_one_page() {
        let hints = (0..9).map(|index| (format!("task-{index:02}"), index == 8)).collect::<Vec<_>>();
        let state = MaintenanceState::default();
        let mut releasable_seen = false;
        for index in 0..3 {
            let turn = state.begin(1 + index * MAINTENANCE_INTERVAL_MS).unwrap().unwrap();
            let page = rotating_page(&hints, turn.release_after.as_deref(), RELEASE_PAGE);
            assert!(!page.is_empty());
            let candidates = MAINTENANCE_PAGE - page.len() as u32;
            assert_eq!(page.len() + candidates as usize, MAINTENANCE_PAGE as usize);
            assert!(candidates >= RELEASE_PAGE as u32, "blocked release hints cannot starve liveness");
            releasable_seen |= page.iter().any(|(_, can_release)| *can_release);
            // Even a skipped busy handle advances this cursor. No DB/IO was
            // performed merely to decide which finite page to inspect next.
            turn.finish(&[], candidates, page.last().map(|(key, _)| key.clone()), true).unwrap();
        }
        assert!(releasable_seen, "eight unreturned tails do not pin the release cursor");
    }
}
