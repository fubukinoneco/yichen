//! Sparse passive-record maintenance under the original native operation lease.
//! No network request, runnable task ledger, or completed-file cleanup lives here.
//! One qualified original locator may be returned to the existing bulk driver.
use std::{collections::BTreeMap, ffi::OsStr, sync::{Arc, Mutex}, thread::{self, JoinHandle}, time::{Duration, Instant}};

use yichen_contracts::{RemoteAuthenticatedSession, TransferActor};
use yichen_interconnect::binary_data::BinaryRangeTransportEvent;
use yichen_interconnect::RemoteTransportErrorKind;
use yichen_transfer::core::CoreError;

use crate::{RemoteClient, state::{ConnectionStatus, IdentityMaterial, Inner, Scope}};
use super::{journal::RecordError, maintenance::{MaintenanceRecovery, State, StateFile},
    platform::{NativeError, NativeFileConfig, NativeFiles, OperationLease, RemoteDirectory, WorkerRecord, decode_path, entity, open_owned, open_private, require_cold_entity},
    record::ReceiverRecord, recovery::{DestinationPurpose, Event, Preparation}, receiver_resume::OriginalReceiverResume,
    upload_resume::UploadPageReport};

const INTERVAL_MS: u64 = 60_000;
const PAGE_ITEMS: usize = 8;
// The original client admits at most 128 sources. Observation overflow only
// disables destructive cleanup; it is not a new transfer or storage quota.
const SOURCE_OBSERVATIONS: usize = 128;

#[derive(Clone, Default)]
pub(crate) struct ReconnectFacts { inner: Arc<Mutex<ReconnectState>> }
struct ReconnectState {
    sources: BTreeMap<(String, String, String, String), ReceiverSourceFacts>,
    started_at: Instant,
    unavailable: bool,
}

impl Default for ReconnectState {
    fn default() -> Self { Self { sources: BTreeMap::new(), started_at: Instant::now(), unavailable: false } }
}

#[derive(Default)]
struct ReceiverSourceFacts { success: Option<u64>, first_loss: Option<ReceiverLoss> }
#[derive(Clone, Copy)]
struct ReceiverLoss { observed_at: u64, started_at: Instant }

pub(crate) struct ReceiverReconnect { key: (String, String, String, String), observed_at: u64 }
pub(crate) struct ReceiverWorkspaceInterruption { key: (String, String, String, String), observed_at: u64 }

impl ReconnectFacts {
    pub(crate) fn note(&self, fact: ReceiverReconnect) {
        let mut state = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if !state.sources.contains_key(&fact.key) && state.sources.len() >= SOURCE_OBSERVATIONS {
            state.unavailable = true;
            return;
        }
        let source = state.sources.entry(fact.key).or_default();
        source.success = Some(source.success.map_or(fact.observed_at, |last| last.max(fact.observed_at)));
        source.first_loss = None;
    }

    /// Only the authenticated workspace connection/keepalive publisher calls
    /// this, never a binary-only failure or a generic Offline/error label.
    pub(crate) fn note_workspace_interruption(&self, fact: ReceiverWorkspaceInterruption) {
        let mut state = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if !state.sources.contains_key(&fact.key) && state.sources.len() >= SOURCE_OBSERVATIONS {
            state.unavailable = true;
            return;
        }
        let source = state.sources.entry(fact.key).or_default();
        // A late failure from an older connection cannot erase a success
        // already published for the same source. Ties are retained safely.
        if source.success.is_some_and(|at| at >= fact.observed_at) { return; }
        source.first_loss.get_or_insert(ReceiverLoss { observed_at: fact.observed_at, started_at: Instant::now() });
    }

    fn latest(&self, key: &(String, String, String, String)) -> Result<Option<u64>, CoreError> {
        let state = self.inner.try_lock().map_err(|_| CoreError::Conflict)?;
        if state.unavailable { return Err(CoreError::EffectUncertain); }
        Ok(state.sources.get(key).and_then(|source| source.success))
    }
}

#[derive(Default)]
pub(crate) struct ReceiverMaintenance { due: u64, skip: usize, running: bool }

impl ReceiverMaintenance {
    /// Keepalive dispatch gets first choice of the original native admission.
    pub(crate) fn select(&mut self, now: u64, available: bool) -> Option<usize> {
        if self.running || now < self.due || !available { return None; }
        self.running = true;
        Some(self.skip)
    }

    /// Invoke only after the original native maintenance handle actually joins.
    pub(crate) fn complete(&mut self, now: u64, report: Option<ReceiverPageReport>) {
        self.running = false;
        self.skip = report.and_then(|report| report.next_skip).unwrap_or(0);
        self.due = now.saturating_add(INTERVAL_MS);
    }
}

/// Captured by the native shell, never from a renderer or remote request.
/// Windows availability and containment remain the original resolver's job.
#[derive(Clone)]
pub struct ReceiverMaintenanceConfig {
    #[cfg(windows)]
    trusted_program_root: std::path::PathBuf,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    native: NativeFileConfig,
}

impl ReceiverMaintenanceConfig {
    #[cfg(windows)]
    pub fn from_trusted_program_root(program_root: &std::path::Path) -> Result<Self, &'static str> {
        if !program_root.is_absolute() { return Err("transfer.source_unavailable"); }
        Ok(Self { trusted_program_root: program_root.to_owned() })
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn native() -> Self { Self { native: NativeFileConfig } }

    fn resolve(&self) -> Result<NativeFileConfig, NativeError> {
        #[cfg(windows)]
        { yichen_file_worker::FileWorkerConfig::production_from_program_root(&self.trusted_program_root) }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        { Ok(self.native.clone()) }
    }
}

/// Owned by the existing maintenance timer. These are physical handles, not
/// a pending-candidate queue; keepalive dispatch runs before each turn.
pub(crate) struct NativeReceiverMaintenance {
    schedule: ReceiverMaintenance,
    page: Option<JoinHandle<Result<(Arc<NativeFiles>, ReceiverPageReport, UploadPageReport), CoreError>>>,
    resumes: Vec<JoinHandle<()>>,
    running_since: u64,
    config: Option<ReceiverMaintenanceConfig>,
    upload_skip: usize,
}

impl NativeReceiverMaintenance {
    pub(crate) fn new(running_since: u64, config: Option<ReceiverMaintenanceConfig>) -> Self {
        Self { schedule: ReceiverMaintenance::default(), page: None, resumes: Vec::new(), running_since, config, upload_skip: 0 }
    }

    pub(crate) fn turn(&mut self, client: &RemoteClient, now: u64) {
        let mut index = 0;
        while index < self.resumes.len() {
            if self.resumes[index].is_finished() { let _ = self.resumes.swap_remove(index).join(); }
            else { index += 1; }
        }
        if self.page.as_ref().is_some_and(|page| page.is_finished()) {
            let joined = self.page.take().expect("finished original page").join().ok();
            let report = joined.as_ref().and_then(|result| result.as_ref().ok()).map(|(_, report, _)| report.clone());
            self.schedule.complete(now, report);
            if let Some(Ok((native, mut report, mut uploads))) = joined {
                self.upload_skip = uploads.next_skip.unwrap_or(0);
                if let Some(candidate) = report.resume.take()
                    && self.resumes.len() < 2
                    && let Ok(work) = client.try_admit()
                    && let Ok(bulk) = client.core.native_file_owner.begin_bulk() {
                    let client = client.clone();
                    let native = native.clone();
                    if let Ok(handle) = thread::Builder::new().name("remote-client-receiver-resume".into())
                        .spawn(move || { let _ = client.resume_original_receiver(&native, candidate, work, bulk); }) {
                        self.resumes.push(handle);
                    }
                }
                if let Some(candidate) = uploads.resume.take()
                    && self.resumes.len() < 2
                    && let Ok(work) = client.try_admit() {
                    let client = client.clone();
                    if let Ok(handle) = thread::Builder::new().name("remote-client-upload-resume".into())
                        .spawn(move || client.resume_original_upload(native, candidate, work)) {
                        self.resumes.push(handle);
                    }
                }
            }
            // A busy original admission/bulk owner drops this candidate. The
            // already-advanced cursor still gives the later originals a turn.
        }
        if self.page.is_some() || now < self.schedule.due || self.running_since == 0 { return; }
        let native = client.core.native_file_owner.ready_receiver_files();
        let config = self.config.clone();
        if native.is_none() && config.is_none() { return; }
        let Some(owner) = client.receiver_maintenance_owner() else { return; };
        let Ok(work) = client.try_admit() else { return; };
        let Some(skip) = self.schedule.select(now, true) else { return; };
        let reconnects = client.core.native_file_owner.receiver_reconnects();
        let client = client.clone();
        let running_since = self.running_since;
        let upload_skip = self.upload_skip;
        match thread::Builder::new().name("remote-client-receiver-page".into()).spawn(move || {
            let _work = work;
            let started = Instant::now();
            // Restart recovery must not depend on opening a view or doing a
            // foreground pick. The original resolver does all availability
            // and containment checks here, outside successful-source locks;
            // acquire keeps the original single-worker startup exclusion.
            let result = (|| {
                let native = match native {
                    Some(native) => native,
                    None => {
                        let config = config.ok_or(CoreError::StorageUnavailable)?.resolve().map_err(native_error)?;
                        client.core.native_file_owner.acquire(&client.core.root, config).map_err(native_error)?
                    },
                };
                let report = client.maintain_original_receivers(&native, &owner, skip, running_since, &reconnects)?;
                let uploads = client.maintain_original_uploads(&native, upload_skip).unwrap_or_else(|error| {
                    client.core.diagnostics.record(crate::FeedbackStage::Transfer,
                        Err(super::download_driver::core_error(error).code()),
                        started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
                    UploadPageReport { next_skip: Some(upload_skip), resume: None }
                });
                Ok((native, report, uploads))
            })();
            if let Err(error) = &result {
                client.core.diagnostics.record(crate::FeedbackStage::Transfer,
                    Err(super::download_driver::core_error(*error).code()),
                    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
            }
            result
        }) {
            Ok(page) => self.page = Some(page),
            Err(_) => self.schedule.complete(now, None),
        }
    }

    pub(crate) fn join(mut self) {
        if let Some(page) = self.page.take() { let _ = page.join(); }
        for resume in self.resumes { let _ = resume.join(); }
    }
}

pub(crate) struct ReceiverMaintenanceOwner {
    epoch: String,
    material: Arc<IdentityMaterial>,
}

impl ReceiverMaintenanceOwner {
    fn storage_owner(&self) -> &str { self.material.identity.identity().person_id().as_str() }
    fn device_id(&self) -> &str { self.material.device.license().device_id().as_str() }
}

impl RemoteClient {
    pub(crate) fn receiver_maintenance_owner(&self) -> Option<ReceiverMaintenanceOwner> {
        let inner = self.core.inner.try_lock().ok()?;
        if inner.stopped { return None; }
        Some(ReceiverMaintenanceOwner { epoch: inner.epoch.clone(), material: inner.identity.clone()? })
    }

    pub(crate) fn maintain_original_receivers(&self, native: &NativeFiles, owner: &ReceiverMaintenanceOwner,
        skip: usize, running_since: u64, reconnects: &ReconnectFacts) -> Result<ReceiverPageReport, CoreError> {
        maintain_page(native, owner.storage_owner(), owner.device_id(), skip, running_since,
            || yichen_interconnect::client::unix_time_ms().map_err(|_| CoreError::StorageUnavailable),
            |prepared, since, now, claim| self.receiver_connection(owner, reconnects, prepared, since, now, running_since, claim))
    }

    /// The original verified-success publisher calls this while it still
    /// holds core.inner, before releasing the successful source state. It must
    /// not be deferred to worker join or depend on an unexpired cached session.
    pub(crate) fn receiver_reconnect_success_locked(inner: &Inner, scope: &Scope,
        session: &RemoteAuthenticatedSession, observed_at: u64) -> Option<ReceiverReconnect> {
        Self::check_locked(inner, scope).ok()?;
        if observed_at == 0 { return None; }
        let source = inner.sources.get(&scope.workspace_id)?;
        let member = &source.record.member_card.as_ref()?.claims.member_id;
        let person = scope.material.identity.identity().person_id().as_str();
        let device = scope.material.device.license().device_id().as_str();
        if session.person_id != person || session.device_id != device
            || !yichen_interconnect::client::session_matches_member_card(&scope.workspace_id,
                source.record.member_card.as_ref(), session) { return None; }
        Some(ReceiverReconnect { key: (person.into(), device.into(), scope.workspace_id.clone(), member.clone()), observed_at })
    }

    pub(crate) fn receiver_workspace_interruption_locked(inner: &Inner, scope: &Scope,
        session: Option<&RemoteAuthenticatedSession>, event: BinaryRangeTransportEvent) -> Option<ReceiverWorkspaceInterruption> {
        Self::check_locked(inner, scope).ok()?;
        let source = inner.sources.get(&scope.workspace_id)?;
        let card = source.record.member_card.as_ref()?;
        let person = scope.material.identity.identity().person_id().as_str();
        let device = scope.material.device.license().device_id().as_str();
        if session.is_some_and(|session| session.person_id != person || session.device_id != device
            || !yichen_interconnect::client::session_matches_member_card(&scope.workspace_id, Some(card), session)) { return None; }
        Some(ReceiverWorkspaceInterruption { key: (person.into(), device.into(), scope.workspace_id.clone(), card.claims.member_id.clone()),
            observed_at: event_millis(event).ok()? })
    }

    pub(crate) fn observe_receiver_workspace_transport_failure(&self, scope: &Scope,
        session: Option<&RemoteAuthenticatedSession>, event: BinaryRangeTransportEvent) {
        if let Ok(inner) = self.core.inner.lock() {
            // A late failure from an old control session cannot label the
            // already-authenticated replacement workspace as disconnected.
            if let Some(session) = session {
                let Some(source) = inner.sources.get(&scope.workspace_id) else { return; };
                let Some(member) = session.member_id.as_deref() else { return; };
                let Ok(Some((current, _))) = self.core.sessions.try_last_success(&scope.workspace_id,
                    scope.material.identity.identity().person_id().as_str(),
                    scope.material.device.license().device_id().as_str(),
                    &source.record.license.claims.tls_certificate_sha256, member) else { return; };
                if current.session_id != session.session_id { return; }
            }
            if let Some(fact) = Self::receiver_workspace_interruption_locked(&inner, scope, session, event) {
            self.core.native_file_owner.receiver_reconnects().note_workspace_interruption(fact);
            }
        }
    }

    pub(crate) fn observe_receiver_workspace_connect_failure(&self, scope: &Scope,
        session: Option<&RemoteAuthenticatedSession>, kind: RemoteTransportErrorKind) {
        if connect_failure_is_workspace_loss(kind) && let Some(event) = BinaryRangeTransportEvent::observe_now() {
            self.observe_receiver_workspace_transport_failure(scope, session, event);
        }
    }

    fn receiver_connection(&self, owner: &ReceiverMaintenanceOwner, reconnects: &ReconnectFacts,
        prepared: &Preparation, since: u64, now: u64, running_since: u64,
        claim: Option<&mut dyn FnMut() -> Result<(), CoreError>>) -> Result<ReceiverConnection, CoreError> {
        let inner = self.core.inner.try_lock().map_err(|_| CoreError::Conflict)?;
        if inner.stopped || inner.epoch != owner.epoch
            || inner.identity.as_ref().is_none_or(|material| !Arc::ptr_eq(material, &owner.material)) {
            return Err(CoreError::Revoked);
        }
        let TransferActor::ServerMember { member_id, device_id } = &prepared.actor else { return Err(CoreError::Conflict); };
        let key = (owner.storage_owner().into(), device_id.clone(), prepared.source_id.clone(), member_id.clone());
        let observations = reconnects.inner.try_lock().map_err(|_| CoreError::Conflict)?;
        let source_facts = observations.sources.get(&key);
        let retained = source_facts.and_then(|source| source.success);
        let first_loss = source_facts.and_then(|source| source.first_loss);
        let cached = match inner.sources.get(&prepared.source_id) {
            Some(source) => {
                if source.status == ConnectionStatus::Connecting { return Ok(ReceiverConnection::Defer); }
                self.core.sessions.try_last_success(&prepared.source_id, owner.storage_owner(), device_id,
                    &source.record.license.claims.tls_certificate_sha256, member_id)
                    .map_err(|_| CoreError::Conflict)?.map(|(_, at)| at)
            }
            None => None,
        };
        let latest = retained.into_iter().chain(cached).max();
        if latest.is_some_and(|at| at > now) || first_loss.is_some_and(|loss| loss.observed_at > now) {
            return Ok(ReceiverConnection::Defer);
        }
        // Millisecond ties cannot establish that the loss followed the
        // authenticated success. Retaining an incomplete cache is safer than
        // guessing event order across a persisted timestamp boundary.
        let after = if since == 0 { first_loss.map_or(0, |loss| loss.observed_at) } else { since };
        if latest.is_some_and(|at| at >= after) {
            return Ok(ReceiverConnection::Reconnected);
        }
        if observations.unavailable { return Ok(ReceiverConnection::Defer); }
        // This callback only issues a RAM token tied to the already-held
        // original lease. No journal, state-file or entity IO holds either
        // successful-source lock. A later success does not recall this attempt
        // or wait for its IO. Only a durable original intent retires the task;
        // an unsuccessful intent append grants no persistent retirement fact.
        if let Some(claim) = claim {
            // A clock written in this run may describe only a failed binary
            // range. Without a genuine workspace loss it cannot authorize
            // workspace-disconnection cleanup. Older-process clocks keep the
            // separately approved full restart-protection window.
            if first_loss.is_none() && since >= running_since { return Ok(ReceiverConnection::Defer); }
            // Wall-clock expiry alone cannot turn a clock correction into
            // twelve hours of current-run continuous loss. A new real loss
            // after a successful reconnect starts its own monotonic window.
            if !monotonic_retirement_due(&observations, first_loss, Instant::now()) {
                return Ok(ReceiverConnection::Defer);
            }
            claim()?;
        }
        Ok(first_loss.map_or(ReceiverConnection::NoReconnect, |loss| ReceiverConnection::LossObserved(loss.observed_at)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReceiverConnection { NoReconnect, LossObserved(u64), Reconnected, Defer }

pub(super) enum ReceiverReturnObservation {
    Interrupted(BinaryRangeTransportEvent),
    Paused,
    AutomaticResumeFailed { session_sha256: String },
}

/// A driver invokes this only after its original writer has returned. Typed
/// transport occurrence survives a control mutation's unknown-effect mapping;
/// no generic error code or UI status is interpreted as workspace disconnect.
pub(super) fn observe_original_return(native: &NativeFiles, prepared: &Preparation,
    observation: ReceiverReturnObservation) -> Result<(), CoreError> {
    observe_original_returns(native, prepared, [observation])
}

pub(super) fn observe_original_returns(native: &NativeFiles, prepared: &Preparation,
    observations: impl IntoIterator<Item = ReceiverReturnObservation>) -> Result<(), CoreError> {
    let mut observations = observations.into_iter().peekable();
    if observations.peek().is_none() { return Ok(()); }
    let _operation = native.admit_operation(&prepared.record_id).map_err(native_error)?;
    let record = ReceiverRecord::recover_for_native_owner(native.reopen_record(&prepared.record_id).map_err(native_error)?,
        &prepared.record_id, &prepared.receiver.storage_owner, &prepared.receiver.device_id).map_err(record_error)?;
    if record.facts().preparation.as_ref().is_none_or(|actual| !returned_preparation_matches(prepared, actual)) {
        return Err(CoreError::Conflict);
    }
    if record.facts().retired || record.facts().receipt.is_some() || record.facts().userdata_missing.is_some() { return Ok(()); }
    if record.facts().retirement_dispatched { return Err(CoreError::EffectUncertain); }
    let mut state = match StateFile::load_or_pause(native.reopen_state(&prepared.record_id).map_err(native_error)?,
        &prepared.record_id).map_err(record_error)? {
        MaintenanceRecovery::Known(state) => state,
        MaintenanceRecovery::ExplicitResumeRequired => return Err(CoreError::EffectUncertain),
    };
    let mut next = state.state().clone();
    for observation in observations { match observation {
        ReceiverReturnObservation::Paused => next.paused = true,
        ReceiverReturnObservation::Interrupted(event) => {
            let at = event_millis(event)?;
            if !next.paused && next.disconnected_since.is_none() { next.disconnected_since = Some(at); }
        },
        ReceiverReturnObservation::AutomaticResumeFailed { session_sha256 } => {
            if session_sha256.len() != 64 || !session_sha256.bytes().all(|byte|
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) { return Err(CoreError::InvalidContract); }
            next.auto_resume_failed_session_sha256 = Some(session_sha256);
        },
    } }
    state.store(next).map_err(record_error)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ReceiverPageReport {
    pub next_skip: Option<usize>,
    pub examined: usize,
    pub retired: usize,
    pub deferred: usize,
    pub unavailable: usize,
    pub resume: Option<OriginalReceiverResume>,
}

pub(super) fn maintain_page(native: &NativeFiles, storage_owner: &str, device_id: &str, skip: usize, running_since: u64,
    mut now: impl FnMut() -> Result<u64, CoreError>,
    mut connection: impl FnMut(&Preparation, u64, u64, Option<&mut dyn FnMut() -> Result<(), CoreError>>) -> Result<ReceiverConnection, CoreError>)
    -> Result<ReceiverPageReport, CoreError> {
    let (records, next_skip) = native.record_page(skip, PAGE_ITEMS).map_err(native_error)?;
    let mut report = ReceiverPageReport { next_skip, ..Default::default() };
    for (after_record, record_id) in records {
        report.examined += 1;
        let result = maintain_original(native, storage_owner, device_id, &record_id, running_since,
            &mut now, &mut connection, if report.resume.is_none() { Some(&mut report.resume) } else { None });
        match result {
            Ok(true) => report.retired += 1,
            Ok(false) | Err(CoreError::Conflict) => report.deferred += 1,
            Err(_) => report.unavailable += 1,
        }
        if report.resume.is_some() {
            // Even a refused/query-only candidate consumes only this turn.
            // Continue after it next time, not after the whole raw page: a bad
            // first task must not permanently hide later queued originals.
            report.next_skip = Some(after_record);
            break;
        }
    }
    Ok(report)
}

fn maintain_original(native: &NativeFiles, storage_owner: &str, device_id: &str, record_id: &str,
    running_since: u64,
    now: &mut impl FnMut() -> Result<u64, CoreError>,
    connection: &mut impl FnMut(&Preparation, u64, u64, Option<&mut dyn FnMut() -> Result<(), CoreError>>) -> Result<ReceiverConnection, CoreError>,
    mut resume: Option<&mut Option<OriginalReceiverResume>>) -> Result<bool, CoreError> {
    // A driver, result reader, or commit owns this same lease through its real
    // lifetime. An idle-count snapshot never substitutes for that exclusion.
    let operation = native.admit_operation(record_id).map_err(native_error)?;
    // Manual/unknown state refuses both automatic recovery and cleanup. The
    // sparse page reads at most the original bounded journals, never received
    // bodies. Missing clocks are filled only from a real workspace loss fact.
    let mut state = match native.reopen_state(record_id) {
        Ok(storage) => match StateFile::load_or_pause(storage, record_id).map_err(record_error)? {
            MaintenanceRecovery::Known(state) => state,
            MaintenanceRecovery::ExplicitResumeRequired => return Ok(false),
        },
        Err(NativeError::NotFound) => return Ok(false),
        Err(error) => return Err(native_error(error)),
    };
    if state.state().paused || state.state().disconnected_since.is_none() && resume.is_none() { return Ok(false); }
    let mut record = ReceiverRecord::recover_for_native_owner(native.reopen_record(record_id).map_err(native_error)?,
        record_id, storage_owner, device_id).map_err(record_error)?;
    if record.facts().retired || record.facts().confirmed || record.facts().userdata_missing.is_some() { return Ok(false); }
    // A missing Retired acknowledgement is uncertain, not permission to
    // replay deletion, recreate a stage, or forget the original operation.
    if record.facts().retirement_dispatched { return Err(CoreError::EffectUncertain); }
    let prepared = record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?.clone();
    if prepared.selection.private_directory_name != format!("yichen-receive-{}", prepared.receiver.preparation_id)
        || prepared.selection.staging_name != "content.bin" { return Err(CoreError::Conflict); }
    let at = now()?;
    match connection(&prepared, state.state().disconnected_since.unwrap_or(0), at, None)? {
        ReceiverConnection::Defer => return Ok(false),
        ReceiverConnection::Reconnected => {
            if state.state().disconnected_since.is_some() {
                let mut connected = state.state().clone(); connected.disconnected_since = None;
                state.store(connected).map_err(record_error)?;
            }
            if let Some(resume) = resume.as_mut() {
                **resume = OriginalReceiverResume::from_original(record.facts(), state.state())?;
            }
            return Ok(false);
        }
        ReceiverConnection::LossObserved(observed_at) => {
            if observed_at == 0 || observed_at > at { return Err(CoreError::InvalidState); }
            if state.state().disconnected_since.is_none() {
                let mut disconnected = state.state().clone(); disconnected.disconnected_since = Some(observed_at);
                state.store(disconnected).map_err(record_error)?;
            }
        },
        ReceiverConnection::NoReconnect => {},
    }
    let since = state.state().disconnected_since.unwrap_or(0);
    if since == 0 || !record.facts().retirement_allowed() { return Ok(false); }
    // A previous process may have observed a reconnect before its passive page
    // cleared this clock. Preserve since, but require another full protected
    // running window instead of guessing or retaining the old cache forever.
    if !protected_retirement_due(state.state(), running_since, at) { return Ok(false); }
    let parent = original_parent(native, &prepared)?;
    let private = open_private(&parent, OsStr::new(&prepared.selection.private_directory_name),
        &prepared.selection.private_directory, true).map_err(native_error)?;
    let maximum = record.facts().descriptor.as_ref().map(|descriptor| descriptor.total_bytes)
        .or(prepared.total_bytes).or_else(|| prepared.published_source.as_ref().map(|source| source.max_bytes()))
        .ok_or(CoreError::InvalidState)?;
    let mut held = open_owned(&private, OsStr::new(&prepared.selection.staging_name),
        &prepared.selection.staging, maximum).map_err(native_error)?;
    let before = held.snapshot().map_err(native_error)?;
    if before.directory || before.length > maximum
        || entity(before).map_err(native_error)? != prepared.selection.staging { return Err(CoreError::Conflict); }
    if entity(parent.snapshot().map_err(native_error)?).map_err(native_error)? != prepared.selection.parent
        || entity(private.snapshot().map_err(native_error)?).map_err(native_error)? != prepared.selection.private_directory
        || held.snapshot().map_err(native_error)? != before { return Err(CoreError::Conflict); }
    let at = now()?;
    if !protected_retirement_due(state.state(), running_since, at) { return Ok(false); }
    // The short successful-source lock orders a verified success against one
    // expiry grant. Only this original lease can use the non-cloneable token;
    // the grant never owns a connection or creates a second task ledger.
    let mut claim = None;
    let mut issue = || {
        if !protected_retirement_due(state.state(), running_since, at) { return Err(CoreError::Conflict); }
        claim = Some(ReceiverExpiryClaim { _operation: &operation, record_id: record_id.into(), since, decided_at: at });
        Ok(())
    };
    let decision = connection(&prepared, since, at, Some(&mut issue))?;
    drop(issue);
    match decision {
        ReceiverConnection::Defer => return Ok(false),
        ReceiverConnection::Reconnected => {
            if state.state().disconnected_since.is_some() {
                let mut connected = state.state().clone(); connected.disconnected_since = None;
                state.store(connected).map_err(record_error)?;
            }
            if let Some(resume) = resume.as_mut() {
                **resume = OriginalReceiverResume::from_original(record.facts(), state.state())?;
            }
            return Ok(false);
        }
        ReceiverConnection::NoReconnect | ReceiverConnection::LossObserved(_) => {},
    }
    claim.ok_or(CoreError::Conflict)?.persist_intent(&mut record)?;
    held.remove_owned().map_err(|_| CoreError::EffectUncertain)?;
    record.append(Event::Retired).map_err(|_| CoreError::EffectUncertain)?;
    Ok(true)
}

fn event_millis(event: BinaryRangeTransportEvent) -> Result<u64, CoreError> {
    event.observed_at().duration_since(std::time::UNIX_EPOCH).ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok()).filter(|at| *at > 0).ok_or(CoreError::InvalidState)
}

fn connect_failure_is_workspace_loss(kind: RemoteTransportErrorKind) -> bool {
    matches!(kind, RemoteTransportErrorKind::ConnectFailed | RemoteTransportErrorKind::ConnectTimedOut
        | RemoteTransportErrorKind::TlsHandshakeTimedOut)
}

fn returned_preparation_matches(original: &Preparation, actual: &Preparation) -> bool {
    let mut expected = original.clone();
    if let Some(published) = &original.published_source
        && let (Some(source), Some(bytes)) = (&actual.source, actual.total_bytes) {
        if !published.matches_source(source, bytes, actual.expected_sha256.as_deref())
            || original.source.as_ref().is_some_and(|source| Some(source) != actual.source.as_ref())
            || original.total_bytes.is_some_and(|bytes| Some(bytes) != actual.total_bytes)
            || original.expected_sha256.as_ref().is_some_and(|sha| Some(sha) != actual.expected_sha256.as_ref()) {
            return false;
        }
        // A real Bound event may resolve the original published expectation.
        // Every immutable owner/locator/selector/purpose field stays exact;
        // the qualified journal has already validated that Bound transition.
        expected.source = actual.source.clone(); expected.total_bytes = actual.total_bytes;
        expected.expected_sha256 = actual.expected_sha256.clone();
    }
    expected == *actual
}

fn monotonic_retirement_due(state: &ReconnectState, loss: Option<ReceiverLoss>, at: Instant) -> bool {
    let retention = Duration::from_millis(yichen_transfer::core::DISCONNECTION_RETENTION_MS);
    at.checked_duration_since(state.started_at).is_some_and(|elapsed| elapsed >= retention)
        && loss.is_none_or(|loss| at.checked_duration_since(loss.started_at).is_some_and(|elapsed| elapsed >= retention))
}

#[cfg(test)]
fn retire_original(native: &NativeFiles, storage_owner: &str, device_id: &str, record_id: &str, running_since: u64,
    now: &mut impl FnMut() -> Result<u64, CoreError>,
    connection: &mut impl FnMut(&Preparation, u64, u64, Option<&mut dyn FnMut() -> Result<(), CoreError>>) -> Result<ReceiverConnection, CoreError>)
    -> Result<bool, CoreError> {
    maintain_original(native, storage_owner, device_id, record_id, running_since, now, connection, None)
}

struct ReceiverExpiryClaim<'lease> {
    _operation: &'lease OperationLease,
    record_id: String,
    since: u64,
    decided_at: u64,
}

impl ReceiverExpiryClaim<'_> {
    fn persist_intent(self, record: &mut ReceiverRecord<WorkerRecord>) -> Result<(), CoreError> {
        if record.facts().preparation.as_ref().is_none_or(|prepared| prepared.record_id != self.record_id)
            || !record.facts().retirement_allowed() { return Err(CoreError::Conflict); }
        // A confirmed durable original intent is still mandatory for delete.
        // This attempt never deletes after an append error. Recovery retains a
        // full durable intent, quarantines an uncertain tail, or may restore a
        // proved complete old prefix with no intent and no deletion performed.
        record.append(Event::RetireIntent { disconnected_since: self.since, decided_at: self.decided_at }).map_err(record_error)
    }
}

fn protected_retirement_due(state: &State, running_since: u64, at: u64) -> bool {
    running_since > 0 && state.retirement_due(at) && state.disconnected_since.is_some_and(|since|
        at.checked_sub(since.max(running_since)).is_some_and(|elapsed|
            elapsed >= yichen_transfer::core::DISCONNECTION_RETENTION_MS))
}

fn original_parent(native: &NativeFiles, prepared: &Preparation) -> Result<RemoteDirectory, CoreError> {
    require_cold_entity(&prepared.selection.parent).map_err(native_error)?;
    require_cold_entity(&prepared.selection.private_directory).map_err(native_error)?;
    require_cold_entity(&prepared.selection.staging).map_err(native_error)?;
    let parent = match prepared.purpose {
        DestinationPurpose::UserSelected => native.open_selected_directory(
            &decode_path(&prepared.selection.parent_path_native).map_err(native_error)?).map_err(native_error)?,
        DestinationPurpose::PrivateAppearanceCache { .. } | DestinationPurpose::PrivateMediaResult { .. } => {
            let (parent, _, _) = native.cache_parent(&prepared.receiver.storage_owner, false).map_err(native_error)?;
            parent
        }
        DestinationPurpose::PrivateUserDataResult { .. } => {
            let (parent, _, _) = native.userdata_parent(&prepared.receiver.storage_owner, false).map_err(native_error)?;
            parent
        }
    };
    if entity(parent.snapshot().map_err(native_error)?).map_err(native_error)? != prepared.selection.parent {
        return Err(CoreError::Conflict);
    }
    Ok(parent)
}

fn native_error(error: NativeError) -> CoreError {
    match error {
        NativeError::Conflict | NativeError::VersionConflict => CoreError::Conflict,
        NativeError::LimitExceeded => CoreError::LimitExceeded,
        NativeError::EffectUncertain => CoreError::EffectUncertain,
        _ => CoreError::StorageUnavailable,
    }
}

fn record_error(error: RecordError) -> CoreError {
    match error { RecordError::Limited => CoreError::LimitExceeded, RecordError::Invalid => CoreError::InvalidContract,
        RecordError::Quarantined | RecordError::Unavailable => CoreError::EffectUncertain }
}

#[cfg(test)]
#[path = "receiver_retirement_tests.rs"]
mod tests;

#[cfg(test)]
pub(super) fn receiver_fixture() -> Preparation { tests::prepared() }
