//! One captured host journal and one application scheduler. Domain handles are
//! private leases, never a second task/status database or wire authority.
use super::{DesktopInterconnectState, RegisteredSourceWork, RemoteCapabilitySession, ServerContentProfile, ServerHostContext};
use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::component_user_data::bulk::{CapturedUserDataBulkCall, CapturedUserDataBulkSource, UserDataBulkIntent};
use crate::local_file_runtime::{CapturedLocalFileDomain, captured_owner_domain};
use crate::pixel_ai_appearance_cache::{AppearanceCache, AppearanceCommitFence,
    AppearancePublishedSourceBinding, AppearanceUploadPreparationSource};
use crate::postgres::{DesktopPostgresState, WorkspaceStorageGeneration};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use sha2::Digest;
use tauri::{AppHandle, Manager};
use yichen_contracts::*;
use yichen_interconnect::binary_data::{
    AuthorizedBinaryTransfer, BinaryDataError, BinaryRangeActivity, BinaryRangeRequest,
    BinaryRangeTransportObserver, BinaryTransferAuthority, BinaryTransferDomain,
};
use yichen_interconnect::{verify_transfer_received_stream, verify_transfer_receiver_receipt};
use yichen_local_files::{FileError, FileTransferLimits, LocalFileTransferSource,
    LocalFileTransferSourceCheckpoint, UploadPreparationSource, DownloadPreparationState};
use yichen_server::{
    PostgresServerAuthorizationStore, ServerAuthorizationCatalog, ServerAuthorizationError,
    ServerAuthorizedEffectError, SharedMemberContext,
};
use yichen_transfer::core::{
    AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError, CoreLimits, SourceSnapshot,
    TransferSink, TransferSource,
};
use yichen_transfer::{
    CanonicalTransferPurpose, CanonicalTransferPreparation, ComponentAssetBinding, ComponentUserDataBinding,
    CanonicalTransferTask, CanonicalTransferWorkerLease, PersistedTransferSession, PostgresTransferStore,
    SharedTransferScheduler, TaskVisibility,
};
use yichen_transfer::scheduler::{ScheduledTransfer, TrafficClass};

const TASK_LIMIT: usize = 128;
const TASK_LIFETIME_MS: u64 = 24 * 60 * 60 * 1_000;
const TICKET_LIFETIME_MS: u64 = 5 * 60 * 1_000;

pub(super) fn native_file_owner_context(scope: &AuthenticatedInterconnectScope)
    -> Result<AuthenticatedTransferContext, CoreError> {
    local_move::owner_context(scope)
}

pub(super) fn native_file_error(error: FileError) -> CoreError { file_error(error) }

#[path = "transfer_host_intake.rs"]
mod intake;
#[path = "transfer_host_activity.rs"]
mod activity;
#[path = "transfer_host_lifecycle.rs"]
mod lifecycle;
#[path = "transfer_host_restoration.rs"]
mod restoration;
#[path = "transfer_host_retirement.rs"]
mod retirement;
#[path = "transfer_host_userdata.rs"]
mod userdata;
#[path = "transfer_host_owner_projection.rs"]
mod owner_projection;
pub(crate) use owner_projection::CapturedNativeTransferSource;
#[path = "transfer_host_local_move.rs"]
mod local_move;
pub(crate) use local_move::move_file_error as move_core_error;
#[path = "transfer_host_personal_appearance.rs"]
mod personal_appearance;
pub(crate) use personal_appearance::{NativePersonalAppearanceTransferAdmission,
    PersonalAppearanceNativeAuthority, PersonalAppearanceNativeHost, PersonalAppearanceTransferService};
#[path = "conversation_media_transfer.rs"]
pub(crate) mod conversation_media;
pub(crate) use conversation_media::{ConversationMediaNativeAuthority, ConversationMediaNativeHost, ConversationMediaTransferService,
    ConversationMediaBinaryComposition};

#[cfg(test)]
mod held_sink_fixture { include!("transfer_host_fixture/held_sink.rs"); }
#[cfg(test)]
mod file_consumer_gate { include!("transfer_host_fixture/file_consumer_gate.rs"); }
#[cfg(test)]
pub(super) use file_consumer_gate::FileConsumerTestGate;

pub(crate) struct DesktopTransferHostState {
    scheduler: SharedTransferScheduler,
    hosts: Mutex<BTreeMap<String, Arc<HostTransferRuntime>>>,
    personal_appearance_hosts: Mutex<BTreeMap<String, Arc<PersonalAppearanceTransferService>>>,
    conversation_media_hosts: Mutex<BTreeMap<String, Arc<ConversationMediaTransferService>>>,
    conversation_media_capabilities: Mutex<BTreeMap<String,Option<ConversationContentCapabilitiesV1>>>,
    receiver_ranges:Mutex<BTreeMap<String,Weak<activity::TaskRangeCounter>>>,
    local_copies: Mutex<BTreeMap<String, Arc<local_move::OwnerLocalCopyRuntime>>>,
    maintenance_after: Mutex<Option<String>>,
}

impl Default for DesktopTransferHostState {
    fn default() -> Self {
        Self {
            scheduler: SharedTransferScheduler::new(yichen_transfer::scheduler::SchedulerLimits::default())
                .expect("built-in transfer scheduler limits"),
            hosts: Mutex::new(BTreeMap::new()),
            personal_appearance_hosts: Mutex::new(BTreeMap::new()),
            conversation_media_hosts: Mutex::new(BTreeMap::new()),
            conversation_media_capabilities: Mutex::new(BTreeMap::new()),
            receiver_ranges:Mutex::new(BTreeMap::new()),
            local_copies: Mutex::new(BTreeMap::new()),
            maintenance_after: Mutex::new(None),
        }
    }
}

pub(crate) struct HostTransferRuntime {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    storage_generation: WorkspaceStorageGeneration,
    source_id: String,
    host: Mutex<Weak<ServerHostContext>>,
    journal: Arc<PostgresTransferStore>,
    authorization: Arc<PostgresServerAuthorizationStore>,
    scheduler: SharedTransferScheduler,
    tasks: Arc<intake::HostTaskRegistry>,
    maintenance: Arc<lifecycle::MaintenanceState>,
    #[cfg(test)]
    verify_commit_barrier: Mutex<Option<Arc<VerifyCommitTestBarrier>>>,
    #[cfg(test)]
    restore_ack_loss: Mutex<Option<UnifiedTransferIdentity>>,
    #[cfg(test)]
    cancel_ack_loss: Mutex<Option<UnifiedTransferIdentity>>,
    #[cfg(test)]
    file_read_gate: Mutex<Option<Arc<FileConsumerTestGate>>>,
    #[cfg(test)]
    initial_ticket_gate: Mutex<Option<Arc<FileConsumerTestGate>>>,
}

#[cfg(test)]
pub(super) struct VerifyCommitTestBarrier {
    pub(super) entered: std::sync::mpsc::Sender<()>,
    pub(super) release: Mutex<std::sync::mpsc::Receiver<()>>,
}

#[derive(Clone, PartialEq, Eq)]
enum DomainBinding {
    File,
    LocalFileMove,
    Appearance { member: String, version: String, asset: String, owner_member: String },
    PersonalAppearance {binding:yichen_contracts::PersonalAppearanceTransferBinding,source:Arc<crate::personal_pixel_room::PersonalAppearanceProjectionSource>},
    ComponentAsset(ComponentAssetBinding),
    UserData(CanonicalTransferPurpose),
}

enum HostedIo {
    FileDownload(HostedFileDownload),
    AppearanceDownload(Option<Box<dyn TransferSource + Send>>),
    UserDataDownload(Option<CapturedUserDataBulkSource>),
    Upload { session: PersistedTransferSession, sink: HostedUploadSink },
    UploadUnavailable,
    LocalFileMove(local_move::OwnerLocalCopyIo),
    LocalFileMoveUnavailable,
}

enum HostedUploadSink {
    Domain(Box<dyn TransferSink + Send>),
    UserData(crate::remote_component_file_assets::NativeUploadStageSink),
}
impl HostedUploadSink {
    fn as_ref(&self) -> &(dyn TransferSink + Send + 'static) {
        match self { Self::Domain(sink) => sink.as_ref(), Self::UserData(sink) => sink }
    }
    fn as_mut(&mut self) -> &mut (dyn TransferSink + Send + 'static) {
        match self { Self::Domain(sink) => sink.as_mut(), Self::UserData(sink) => sink }
    }
}
impl std::ops::Deref for HostedUploadSink {
    type Target = dyn TransferSink + Send;
    fn deref(&self) -> &Self::Target { self.as_ref() }
}
impl HostedIo {
    fn is_held(&self) -> bool {
        match self {
            Self::Upload { .. } | Self::LocalFileMove(_) => true,
            Self::FileDownload(download) => download.source.is_some(),
            Self::AppearanceDownload(source) => source.is_some(),
            Self::UserDataDownload(source) => source.is_some(),
            Self::UploadUnavailable | Self::LocalFileMoveUnavailable => false,
        }
    }
}

struct HostedFileDownload {
    source: Option<LocalFileTransferSource>,
    checkpoint: LocalFileTransferSourceCheckpoint,
}

struct HostedTask {
    identity: UnifiedTransferIdentity,
    context: AuthenticatedTransferContext,
    binding: DomainBinding,
    io: HostedIo,
    restore_required: bool,
    finish_running: bool,
}
impl HostedTask {
    fn retains_completed_userdata_input(&self, task: &CanonicalTransferTask, now: u64) -> bool {
        matches!(self.io, HostedIo::Upload { sink: HostedUploadSink::UserData(_), .. })
            && matches!(task.purpose, Some(CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(_)))
            && task.progress.state == UnifiedTransferState::Completed && task.userdata_finalization.is_none()
            && now < task.expires_at_unix_ms
    }
}

struct HostedTaskHandle {
    binding: DomainBinding,
    inner: Mutex<HostedTask>,
    ranges: Arc<activity::TaskRangeCounter>,
    release_requested: AtomicBool,
}
impl std::ops::Deref for HostedTaskHandle {
    type Target = Mutex<HostedTask>;
    fn deref(&self) -> &Self::Target { &self.inner }
}
impl HostedTaskHandle {
    fn new(task: HostedTask, maintenance: &Arc<lifecycle::MaintenanceState>) -> Self {
        let ranges = Arc::new(activity::TaskRangeCounter::for_context(&task.context, maintenance));
        Self { binding: task.binding.clone(), inner: Mutex::new(task), ranges, release_requested: AtomicBool::new(false) }
    }
    fn request_terminal_release(&self) -> bool {
        let Ok(hosted) = self.try_lock() else { return false; };
        if hosted.finish_running || !hosted.io.is_held() { return false; }
        drop(hosted);
        !self.release_requested.swap(true, std::sync::atomic::Ordering::AcqRel)
    }
}

fn with_cold_upload_io<T>(handle: Option<&HostedTaskHandle>, recover: impl FnOnce() -> Result<Option<T>, CoreError>)
    -> Result<Option<T>, CoreError> {
    let _idle = match handle {
        Some(handle) => match handle.ranges.try_idle()? { Some(idle) => Some(idle), None => return Ok(None) },
        None => None,
    };
    let _hosted = match handle {
        Some(handle) => match handle.try_lock() {
            Ok(hosted) if !hosted.finish_running && !hosted.io.is_held() => Some(hosted),
            Ok(_) | Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(_) => return Err(CoreError::StorageUnavailable),
        }, None => None,
    };
    recover()
}

struct CurrentGuard {
    runtime: Weak<HostTransferRuntime>,
    binding: DomainBinding,
    qualification: SessionQualification,
}

#[derive(Clone, Copy)]
enum SessionQualification {
    Refresh,
    CurrentOnly,
}

struct VerificationGuard {
    current: Arc<dyn AuthorizationGuard + Send + Sync>,
    lease: Arc<Mutex<CanonicalTransferWorkerLease>>,
}
impl AuthorizationGuard for VerificationGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint) -> Result<(), CoreError> {
        self.lease.lock().map_err(|_| CoreError::EffectUncertain)?.check_connection()?;
        self.current.authorize(context, descriptor, point)
    }
}

struct VerificationSink<'a> {
    inner: &'a mut dyn TransferSink,
    lease: Arc<Mutex<CanonicalTransferWorkerLease>>,
    #[cfg(test)]
    commit_barrier: Option<Arc<VerifyCommitTestBarrier>>,
}
impl VerificationSink<'_> {
    fn check_lease(&self) -> Result<(), CoreError> {
        self.lease.lock().map_err(|_| CoreError::EffectUncertain)?.check_connection()
    }
}
impl TransferSink for VerificationSink<'_> {
    fn expected_storage_owner(&self, descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext)
        -> Result<String, CoreError> { self.check_lease()?; self.inner.expected_storage_owner(descriptor, context) }
    fn write_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging: &str, offset: u64, bytes: &[u8])
        -> Result<(), CoreError> { self.check_lease()?; self.inner.write_chunk(descriptor, staging, offset, bytes) }
    fn read_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging: &str, offset: u64, length: u32)
        -> Result<Vec<u8>, CoreError> { self.check_lease()?; self.inner.read_chunk(descriptor, staging, offset, length) }
    fn read_resume_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging: &str, offset: u64, length: u32)
        -> Result<Vec<u8>, CoreError> { self.check_lease()?; self.inner.read_resume_chunk(descriptor, staging, offset, length) }
    fn qualify_resume(&self, descriptor: &UnifiedTransferDescriptor, staging: &str, context: &AuthenticatedTransferContext)
        -> Result<(), CoreError> { self.check_lease()?; self.inner.qualify_resume(descriptor, staging, context) }
    fn qualify_current_write(&self, descriptor: &UnifiedTransferDescriptor, staging: &str, context: &AuthenticatedTransferContext)
        -> Result<(), CoreError> { self.check_lease()?; self.inner.qualify_current_write(descriptor, staging, context) }
    fn commit(&mut self, request: CommitRequest<'_>, context: &AuthenticatedTransferContext, guard: &dyn AuthorizationGuard)
        -> Result<TransferCommitReceipt, CoreError> {
        self.check_lease()?;
        #[cfg(test)]
        if let Some(barrier) = self.commit_barrier.take() {
            let _ = barrier.entered.send(());
            let _ = barrier.release.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).recv();
        }
        self.inner.commit(request, context, guard)
    }
    fn lookup_receipt(&mut self, descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext)
        -> Result<Option<TransferCommitReceipt>, CoreError> { self.check_lease()?; self.inner.lookup_receipt(descriptor, context) }
}

impl DesktopTransferHostState {
    pub(in crate::interconnect_runtime) fn personal_receiver_counter(&self,key:&str,context:&AuthenticatedTransferContext)
        ->Result<Arc<activity::TaskRangeCounter>,CoreError>{
        let mut entries=self.receiver_ranges.lock().map_err(|_|CoreError::StorageUnavailable)?;
        entries.retain(|_,entry|entry.strong_count()>0);
        if let Some(counter)=entries.get(key).and_then(Weak::upgrade){return Ok(counter);}
        if entries.len()>=TASK_LIMIT{return Err(CoreError::LimitExceeded);}
        let counter=Arc::new(activity::TaskRangeCounter::for_receiver_context(context));
        entries.insert(key.to_owned(),Arc::downgrade(&counter));Ok(counter)
    }
    pub(crate) fn local_copy_for_owner(&self, app: &AppHandle, scope: &AuthenticatedInterconnectScope)
        -> Result<Arc<local_move::OwnerLocalCopyRuntime>, CoreError> {
        let domain = captured_owner_domain(app, scope).map_err(file_error)?;
        let context = local_move::owner_context(scope)?;
        self.local_copy_for_captured(app, scope, domain, context)
    }

    pub(crate) fn local_copy_for_captured(&self, app: &AppHandle, scope: &AuthenticatedInterconnectScope,
        domain: CapturedLocalFileDomain, context: AuthenticatedTransferContext)
        -> Result<Arc<local_move::OwnerLocalCopyRuntime>, CoreError> {
        domain.validate_current_scope().map_err(file_error)?;
        let (journal, storage_generation) = app.state::<DesktopPostgresState>()
            .transfer_storage_for_workspace(scope.profile.workspace_database_key())
            .map_err(|_| CoreError::StorageUnavailable)?;
        let key = fingerprint(&(local_move::source_key(scope, &context)?, storage_generation.id()))?;
        let mut copies = self.local_copies.lock().map_err(|_| CoreError::StorageUnavailable)?;
        if let Some(runtime) = copies.get(&key) {
            runtime.check_scope()?;
            return Ok(Arc::clone(runtime));
        }
        copies.retain(|_, runtime| Arc::strong_count(runtime) > 1);
        if copies.len() >= TASK_LIMIT { return Err(CoreError::LimitExceeded); }
        let runtime = local_move::OwnerLocalCopyRuntime::new(app, scope.clone(), domain, context,
            self.scheduler.clone(), (journal, storage_generation))?;
        copies.insert(key, Arc::clone(&runtime));
        Ok(runtime)
    }

    pub(super) fn scheduler(&self) -> SharedTransferScheduler { self.scheduler.clone() }

    pub(crate) fn completed_component_input(
        &self, app: &AppHandle,
        call: &crate::remote_component_instances::PreparedRemoteComponentStandardToolCall<'_>,
        identity: &UnifiedTransferIdentity, asset_id: &str,
    ) -> Result<CanonicalTransferTask, CoreError> {
        self.completed_component_input_for_owner(app, call.host(), call.owner(),
            &call.instance().instance_id, identity, asset_id)
    }

    pub(crate) fn completed_component_input_for_owner(
        &self, app: &AppHandle, scope: &AuthenticatedInterconnectScope,
        owner: &yichen_components::NetworkComponentInstanceOwner, originating_instance_id: &str,
        identity: &UnifiedTransferIdentity, asset_id: &str,
    ) -> Result<CanonicalTransferTask, CoreError> {
        let native = app.state::<DesktopIdentityState>();
        native.check_interconnect_scope(scope).map_err(|_| CoreError::Revoked)?;
        let member = owner.member_id.as_ref().ok_or(CoreError::AuthorizationDenied)?;
        if identity.source_id != owner.workspace_id { return Err(CoreError::AuthorizationDenied); }
        let journal = app.state::<DesktopPostgresState>()
            .transfers_for_workspace(scope.profile.workspace_database_key())
            .map_err(|_| CoreError::StorageUnavailable)?;
        let task = journal.canonical_task(identity)?.ok_or(CoreError::Conflict)?;
        if task.actor != (TransferActor::ServerMember { member_id: member.clone(), device_id: owner.device_id.clone() })
            || task.visibility != TaskVisibility::Shared {
            return Err(CoreError::AuthorizationDenied);
        }
        let Some(CanonicalTransferPurpose::ComponentAssetUpload(binding)) = &task.purpose
            else { return Err(CoreError::Conflict); };
        if binding.host_owner_person_id != scope.native.owner_person_id
            || binding.host_personal_workspace_id != scope.native.personal_workspace_id
            || binding.component_id != owner.component_id
            || binding.originating_instance_id != originating_instance_id
            || binding.asset_id != asset_id {
            return Err(CoreError::Conflict);
        }
        if task.progress.state != UnifiedTransferState::Completed || task.receipt.is_none() {
            return Err(CoreError::InvalidState);
        }
        native.check_interconnect_scope(scope).map_err(|_| CoreError::Revoked)?;
        Ok(task)
    }

    pub(super) fn for_server(
        &self,
        app: &AppHandle,
        host: &Arc<ServerHostContext>,
    ) -> Result<Arc<HostTransferRuntime>, CoreError> {
        let scope = host.file_source.as_ref().ok_or(CoreError::SourceUnavailable)?
            .checked_scope().map_err(|_| CoreError::AuthorizationDenied)?.clone();
        let postgres = app.state::<DesktopPostgresState>();
        let (journal, storage_generation) = postgres.transfer_storage_for_workspace(scope.profile.workspace_database_key())
            .map_err(|_| CoreError::StorageUnavailable)?;
        if host.database_instance.as_ref().is_some_and(|instance|
            instance.id() != storage_generation.instance_id() || !instance.is_current()) {
            return Err(CoreError::StorageUnavailable);
        }
        let key = fingerprint(&(scope.epoch.as_str(), scope.profile.workspace_database_key(),
            host.license.claims.workspace_id.as_str(), host.license.claims.server_id.as_str(), storage_generation.id()))?;
        let mut hosts = self.hosts.lock().map_err(|_| CoreError::StorageUnavailable)?;
        if let Some(runtime) = hosts.get(&key) {
            runtime.check_scope()?;
            *runtime.host.lock().map_err(|_| CoreError::StorageUnavailable)? = Arc::downgrade(host);
            return Ok(Arc::clone(runtime));
        }
        hosts.retain(|_, value| Arc::strong_count(value) > 1);
        if hosts.len() >= 8 { return Err(CoreError::LimitExceeded); }
        let client = postgres.connect_primary_server_database_for_authorization_scope(&scope, &host.license)
            .map_err(|_| CoreError::StorageUnavailable)?;
        if !storage_generation.is_current() {
            return Err(CoreError::StorageUnavailable);
        }
        let catalog = ServerAuthorizationCatalog::new(vec![], vec![]).map_err(auth_error)?;
        let runtime = Arc::new(HostTransferRuntime {
            app: app.clone(), scope, source_id: host.license.claims.workspace_id.clone(),
            storage_generation,
            host: Mutex::new(Arc::downgrade(host)), journal,
            authorization: Arc::new(PostgresServerAuthorizationStore::new(client, catalog)),
            scheduler: self.scheduler.clone(), tasks: Arc::new(intake::HostTaskRegistry::default()),
            maintenance: Arc::new(lifecycle::MaintenanceState::default()),
            #[cfg(test)]
            verify_commit_barrier: Mutex::new(None),
            #[cfg(test)]
            restore_ack_loss: Mutex::new(None),
            #[cfg(test)]
            cancel_ack_loss: Mutex::new(None),
            #[cfg(test)]
            file_read_gate: Mutex::new(None),
            #[cfg(test)]
            initial_ticket_gate: Mutex::new(None),
        });
        runtime.check_scope()?;
        hosts.insert(key, Arc::clone(&runtime));
        Ok(runtime)
    }
}

impl HostTransferRuntime {
    #[cfg(test)]
    pub(super) fn report_canonical_summary(&self) {
        match self.journal.shared_canonical_tasks(&self.source_id, 0, 128) {
            Ok(tasks) => for task in tasks {
                let finalization_phase = match task.userdata_finalization.as_ref().map(|fact| fact.phase) {
                    None => "absent",
                    Some(yichen_transfer::ComponentUserDataFinalizationPhase::Dispatching) => "dispatching",
                    Some(yichen_transfer::ComponentUserDataFinalizationPhase::Applied) => "applied",
                    Some(yichen_transfer::ComponentUserDataFinalizationPhase::NotApplied) => "not_applied",
                };
                eprintln!("canonical transfer snapshot: state={:?} receipt_present={} verified_bytes={} userdata_finalization_phase={}",
                    task.progress.state, task.receipt.is_some(), task.progress.verified_bytes, finalization_phase);
            },
            Err(error) => eprintln!("canonical transfer snapshot unavailable: {}", control_error(error)),
        }
    }

    #[cfg(test)]
    pub(super) fn set_verify_commit_barrier(&self, barrier: Arc<VerifyCommitTestBarrier>) {
        assert!(self.verify_commit_barrier.lock().unwrap().replace(barrier).is_none());
    }

    #[cfg(test)]
    pub(super) fn set_file_read_gate(&self, gate: Arc<FileConsumerTestGate>) {
        self.file_read_gate.lock().unwrap().replace(gate);
    }

    #[cfg(test)]
    pub(super) fn set_initial_ticket_gate(&self, gate: Arc<FileConsumerTestGate>) {
        self.initial_ticket_gate.lock().unwrap().replace(gate);
    }

    fn check_scope(&self) -> Result<(), CoreError> {
        self.app.state::<DesktopIdentityState>().check_interconnect_scope(&self.scope)
            .map_err(|_| CoreError::Revoked)?;
        if !self.database_binding_is_current() { return Err(CoreError::StorageUnavailable); }
        Ok(())
    }

    pub(super) fn database_binding_is_current(&self) -> bool {
        self.storage_generation.is_current()
    }

    fn host(&self) -> Result<Arc<ServerHostContext>, CoreError> {
        self.check_scope()?;
        self.host.lock().map_err(|_| CoreError::StorageUnavailable)?.upgrade()
            .ok_or(CoreError::SourceUnavailable)
    }

    fn transfer_context(&self, session: &ServerSessionEstablished) -> Result<AuthenticatedTransferContext, CoreError> {
        session.validate().map_err(|_| CoreError::InvalidContract)?;
        if session.workspace_id != self.source_id { return Err(CoreError::AuthorizationDenied); }
        crate::server_pixel_room_appearance::original_server_transfer_context(&self.scope.epoch,session)
    }

    fn qualify(&self, context: &AuthenticatedTransferContext) -> Result<(yichen_server::AuthenticatedServerSession, u64), CoreError> {
        context.validate().map_err(|_| CoreError::AuthorizationDenied)?;
        let host = self.host()?;
        let (session, qualified_at) = host.session_store.refresh_current_session_context(&context.session_binding)
            .map_err(|_| CoreError::Revoked)?;
        host.session_store.assert_shared_session(&session.workspace_id, &session.session_id)
            .map_err(|_| CoreError::AuthorizationDenied)?;
        if self.transfer_context(&session)? != *context { return Err(CoreError::AuthorizationDenied); }
        Ok((session, qualified_at))
    }

    fn qualify_current_only(&self, context: &AuthenticatedTransferContext) -> Result<(yichen_server::AuthenticatedServerSession, u64), CoreError> {
        context.validate().map_err(|_| CoreError::AuthorizationDenied)?;
        let host = self.host()?;
        let (session, qualified_at) = host.session_store.qualify_current_session_context_readonly(&context.session_binding)
            .map_err(|_| CoreError::Revoked)?;
        host.session_store.assert_shared_session(&session.workspace_id, &session.session_id)
            .map_err(|_| CoreError::AuthorizationDenied)?;
        if self.transfer_context(&session)? != *context { return Err(CoreError::AuthorizationDenied); }
        Ok((session, qualified_at))
    }

    fn file_domain(&self, session: &ServerSessionEstablished, context: &AuthenticatedTransferContext) -> Result<CapturedLocalFileDomain, CoreError> {
        captured_owner_domain(&self.app, &self.scope).map_err(file_error)?
            .for_authenticated_server_session(session, context.connection_epoch).map_err(file_error)
    }

    fn guard(self: &Arc<Self>, binding: &DomainBinding) -> Arc<CurrentGuard> {
        Arc::new(CurrentGuard { runtime: Arc::downgrade(self), binding: binding.clone(),
            qualification: SessionQualification::Refresh })
    }

    fn domain_authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        binding: &DomainBinding, point: AuthorizationPoint) -> Result<(), CoreError> {
        let (session, now) = self.qualify(context)?;
        self.domain_authorize_qualified(context, descriptor, binding, point, &session, now)
    }

    fn domain_authorize_qualified(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        binding: &DomainBinding, point: AuthorizationPoint, session: &yichen_server::AuthenticatedServerSession, now: u64) -> Result<(), CoreError> {
        if descriptor.identity.source_id != self.source_id { return Err(CoreError::AuthorizationDenied); }
        let profile = ServerContentProfile::for_device(session.device_type);
        if profile.is_mobile() && !matches!(binding, DomainBinding::Appearance { .. } | DomainBinding::PersonalAppearance { .. }) {
            return Err(CoreError::AuthorizationDenied);
        }
        if let Some(task) = self.journal.canonical_task(&descriptor.identity)? {
            if task.actor != context.actor || task.descriptor != *descriptor { return Err(CoreError::Conflict); }
            if !profile.permits_transfer_task(descriptor, task.purpose.as_ref(), &task.actor, &context.actor) {
                return Err(CoreError::AuthorizationDenied);
            }
            if point != AuthorizationPoint::RecoverReceipt {
                let completed_userdata_read = userdata::completed_source_read(&task, binding, point);
                if !completed_userdata_read && (task.interruption_expired_at(unix_ms())
                    || unix_ms() >= task.expires_at_unix_ms && point != AuthorizationPoint::Resume) {
                    return Err(CoreError::Expired);
                }
                if !completed_userdata_read && (terminal(task.progress.state) || matches!(task.progress.state, UnifiedTransferState::Paused | UnifiedTransferState::Disconnected)
                    && point != AuthorizationPoint::Resume) { return Err(CoreError::InvalidState); }
            }
        } else if point != AuthorizationPoint::Enqueue { return Err(CoreError::Conflict); }
        match binding {
            DomainBinding::File => { self.file_domain(session, context)?.validate_current_scope().map_err(file_error)?; }
            DomainBinding::LocalFileMove => self.file_domain(session, context)?.manager
                .authorize_cross_volume_file_move(&self.file_domain(session, context)?.actor, descriptor, context, point)
                .map_err(file_error)?,
            DomainBinding::UserData(purpose) => self.authorize_userdata_domain(session, context, descriptor, purpose, now)?,
            DomainBinding::ComponentAsset(binding) => {
                let purpose = CanonicalTransferPurpose::ComponentAssetUpload(binding.clone());
                purpose.validate_task(descriptor, &context.actor)?;
                if binding.host_owner_person_id != self.scope.native.owner_person_id
                    || binding.host_personal_workspace_id != self.scope.native.personal_workspace_id {
                    return Err(CoreError::Revoked);
                }
                if let Some(task) = self.journal.canonical_task(&descriptor.identity)?
                    && task.purpose.as_ref() != Some(&purpose) { return Err(CoreError::Conflict); }
                let host = self.host()?;
                if !host.session_store.session_has_capability(&session.session_id, "workspace.read", now)
                    .map_err(|_| CoreError::Revoked)? { return Err(CoreError::AuthorizationDenied); }
                let shared = SharedMemberContext::from_authenticated_session(self.source_id.clone(), session.session_id.clone())
                    .map_err(auth_error)?;
                let permission = format!("component:{}:use", binding.component_id);
                self.authorization.with_shared_effect_if_active(&shared, Some(&permission), now,
                    || Ok::<(), CoreError>(())).map_err(effect_error)?;
            }
            DomainBinding::Appearance { member, version, asset, owner_member } => {
                let host = self.host()?;
                let capability = if descriptor.direction == TransferDirection::Upload { "pixel_room.appearance.write" } else { "pixel_room.asset.read" };
                if !host.session_store.session_has_capability(&session.session_id, capability, now).map_err(|_| CoreError::Revoked)? {
                    return Err(CoreError::AuthorizationDenied);
                }
                if point != AuthorizationPoint::RecoverReceipt {
                    let remote = RemoteCapabilitySession::from_established(session, &self.source_id, &session.session_id)
                        .map_err(|_| CoreError::AuthorizationDenied)?;
                    let (_, manifest, _, current_owner) = host.capability_adapters.transfer_appearance_host(&remote, member, version,
                        descriptor.direction == TransferDirection::Upload, now).map_err(|_| CoreError::AuthorizationDenied)?;
                    if &current_owner != owner_member { return Err(CoreError::Conflict); }
                    let metadata = manifest.asset(asset).map_err(|_| CoreError::Conflict)?;
                    if metadata.byte_length != descriptor.total_bytes || descriptor.expected_sha256.as_ref() != Some(&metadata.sha256) {
                        return Err(CoreError::Conflict);
                    }
                }
            }
            DomainBinding::PersonalAppearance {binding,source}=>{
                binding.validate_task(descriptor,&context.actor).map_err(|_|CoreError::Conflict)?;
                if descriptor.direction!=TransferDirection::Download||binding.host_source_ref.person_id!=self.scope.native.owner_person_id
                    ||binding.host_source_ref.device_id!=self.scope.native.device_id||binding.host_source_ref.source_workspace_id!=self.scope.native.personal_workspace_id
                    {return Err(CoreError::AuthorizationDenied);}
                let host=self.host()?;
                if !host.session_store.session_has_capability(&session.session_id,"pixel_room.asset.read",now).map_err(|_|CoreError::Revoked)?{
                    return Err(CoreError::AuthorizationDenied);
                }
                let remote=RemoteCapabilitySession::from_established(session,&self.source_id,&session.session_id).map_err(|_|CoreError::AuthorizationDenied)?;
                let published=host.capability_adapters.check_personal_pixel_read(&remote,now).map_err(|_|CoreError::AuthorizationDenied)?;
                if published.owner_person_id()!=binding.host_source_ref.person_id{return Err(CoreError::Conflict);}
                if let Some(task)=self.journal.canonical_task(&descriptor.identity)?{
                    if task.purpose.as_ref()!=Some(&CanonicalTransferPurpose::PersonalAppearance(binding.clone())){return Err(CoreError::Conflict);}
                }
                if point!=AuthorizationPoint::RecoverReceipt{source.current(binding)?;}
            }
        }
        self.check_scope()
    }

    fn owned_task(&self, identity: &UnifiedTransferIdentity, context: &AuthenticatedTransferContext) -> Result<CanonicalTransferTask, CoreError> {
        let task = self.journal.canonical_task(identity)?.ok_or(CoreError::Conflict)?;
        if identity.source_id != self.source_id || task.visibility != TaskVisibility::Shared || task.actor != context.actor {
            return Err(CoreError::AuthorizationDenied);
        }
        Ok(task)
    }

    fn handle(&self, identity: &UnifiedTransferIdentity) -> Result<Arc<HostedTaskHandle>, CoreError> {
        self.tasks.get(&identity.transfer_id)
    }

    fn reserve_intake(&self, identity: &UnifiedTransferIdentity, actor: &TransferActor,
        request_sha256: &str) -> Result<intake::IntakeReservation, CoreError> {
        let operation = fingerprint(&(&identity.source_id, &identity.idempotency_key))?;
        let immutable_request = fingerprint(&(actor, request_sha256))?;
        self.tasks.reserve(&operation, &identity.transfer_id, &immutable_request)
    }

    fn reap_terminal_handles(&self) -> Result<(), CoreError> {
        let mut removed = 0;
        for (key, handle) in self.tasks.snapshot()? {
            if !handle.ranges.is_retired()? { continue; }
            self.tasks.remove_if_idle(&key, &handle)?;
            removed += 1;
            if removed == lifecycle::MAINTENANCE_PAGE as usize { break; }
        }
        Ok(())
    }

    fn register_request_work(&self) -> Result<RegisteredSourceWork, CoreError> {
        self.app.state::<DesktopInterconnectState>().register_owned_source_work().map_err(|code| {
            if code == "interconnect.runtime_stopped" { CoreError::Revoked } else { CoreError::StorageUnavailable }
        })
    }

    pub(super) fn manage(self: &Arc<Self>, session: &ServerSessionEstablished, action: TransferManagementRequest, now: u64)
        -> Result<TransferManagementResponse, CoreError> {
        self.manage_registered(session, action, now, self.register_request_work()?)
    }

    pub(super) fn conversation_media_action(&self,session:&ServerSessionEstablished,action:&TransferManagementRequest)->Result<Option<bool>,CoreError>{
        action.validate().map_err(|_|CoreError::InvalidContract)?;
        let context=self.transfer_context(session)?;self.qualify_current_only(&context)?;
        let identity=match action {
            TransferManagementRequest::Enqueue {request}=>return Ok(Some(matches!(request.resource,
                TransferResourceRequest::ConversationMediaUpload {..}|TransferResourceRequest::ConversationMediaDownload {..}
                |TransferResourceRequest::FrameworkConversationMediaDownload {..}
                |TransferResourceRequest::ConversationFileUpload {..}|TransferResourceRequest::ConversationFileDownload {..}))),
            TransferManagementRequest::Queue {..}=>return Ok(Some(false)),
            TransferManagementRequest::Query {identity}|TransferManagementRequest::RenewTicket {identity}
            |TransferManagementRequest::VerifiedRanges {identity,..}|TransferManagementRequest::Pause {identity,..}
            |TransferManagementRequest::Resume {identity,..}|TransferManagementRequest::Cancel {identity,..}
            |TransferManagementRequest::FinishUpload {identity,..}=>identity,
            TransferManagementRequest::PrepareReceiverCommit {proof}=>&proof.claims.descriptor.identity,
            TransferManagementRequest::ReceiverReceipt {proof}=>&proof.claims.receipt.identity,
        };
        if identity.source_id!=context.source_id{return Err(CoreError::AuthorizationDenied);}
        let Some(task)=self.journal.canonical_task(identity)? else{return Ok(None)};
        if task.actor!=context.actor||task.visibility!=TaskVisibility::Shared{return Err(CoreError::AuthorizationDenied);}
        Ok(Some(matches!(task.purpose,Some(CanonicalTransferPurpose::ConversationMedia(_)))))
    }

    pub(super) fn manage_registered(self: &Arc<Self>, session: &ServerSessionEstablished, action: TransferManagementRequest,
        now: u64, source_work: RegisteredSourceWork) -> Result<TransferManagementResponse, CoreError> {
        if !source_work.belongs_to(&self.app.state::<DesktopInterconnectState>()) { return Err(CoreError::AuthorizationDenied); }
        action.validate().map_err(|_| CoreError::InvalidContract)?;
        let context = self.transfer_context(session)?;
        let (qualified, _) = self.qualify(&context)?;
        let profile = ServerContentProfile::for_device(qualified.device_type);
        if let TransferManagementRequest::Enqueue { request } = &action
            && !profile.permits_transfer_resource(&request.resource) {
            return Err(CoreError::AuthorizationDenied);
        }
        let identity = match &action {
            TransferManagementRequest::Query { identity }
            | TransferManagementRequest::Pause { identity, .. }
            | TransferManagementRequest::Cancel { identity, .. }
            | TransferManagementRequest::Resume { identity, .. } => Some(identity),
            TransferManagementRequest::VerifiedRanges { identity, .. }
            | TransferManagementRequest::RenewTicket { identity }
            | TransferManagementRequest::FinishUpload { identity, .. } if profile.is_mobile() => Some(identity),
            TransferManagementRequest::PrepareReceiverCommit { proof } if profile.is_mobile() => Some(&proof.claims.descriptor.identity),
            TransferManagementRequest::ReceiverReceipt { proof } if profile.is_mobile() => Some(&proof.claims.receipt.identity),
            _ => None,
        };
        if let Some(identity) = identity {
            let task = self.owned_task(identity, &context)?;
            if !profile.permits_transfer_task(&task.descriptor, task.purpose.as_ref(), &task.actor, &context.actor) {
                return Err(CoreError::AuthorizationDenied);
            }
            if !profile.is_mobile() {
                let domain = self.file_domain(session, &context)?;
                if domain.manager.is_cross_volume_file_move_task(&domain.actor, &context, &task).map_err(file_error)? {
                    return self.app.state::<DesktopTransferHostState>()
                        .local_copy_for_captured(&self.app, &self.scope, domain, context)?.manage(action, now);
                }
            }
        }
        match action {
            TransferManagementRequest::Enqueue { request } => self.enqueue(session, context, request, now),
            TransferManagementRequest::Query { identity } => {
                let mut task = self.owned_task(&identity, &context)?;
                if task.descriptor.direction == TransferDirection::Upload && matches!(task.progress.state, UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain) {
                    if let Some(recovered) = self.recover_upload_receipt(&task, &context, now)? { task = recovered; }
                }
                self.task_response(&task, &context)
            }
            TransferManagementRequest::Queue { after_sequence, limit } => {
                let rows = self.journal.shared_canonical_tasks(&self.source_id, after_sequence, limit)?;
                let next_sequence = (rows.len() == limit as usize).then(|| rows.last().expect("nonempty limited page").accepted_sequence);
                let mut tasks = Vec::new();
                for row in rows { if let Ok(status) = self.status(&row, &context) { tasks.push(status); } }
                Ok(TransferManagementResponse::Queue { tasks, next_sequence })
            }
            TransferManagementRequest::VerifiedRanges { identity, expected_revision, after_offset, limit } => {
                self.verified_ranges(&identity, &context, expected_revision, after_offset, limit)
            }
            TransferManagementRequest::RenewTicket { identity } => {
                let response = self.renew_ticket(session, &identity, &context, now)?;
                self.userdata_renewed_preparation_response(&identity, &context, response)
            }
            TransferManagementRequest::Pause { identity, expected_revision } => self.pause_task(&identity, &context, expected_revision, now),
            TransferManagementRequest::Cancel { identity, expected_revision } => self.cancel_download_task(&identity, &context, expected_revision, now),
            TransferManagementRequest::Resume { identity, expected_revision } => {
                let response = self.resume(session, &context, &identity, expected_revision, now)?;
                self.userdata_renewed_preparation_response(&identity, &context, response)
            }
            TransferManagementRequest::FinishUpload { identity, expected_revision } => self.finish_upload(session, &identity, &context,
                expected_revision, now, source_work),
            TransferManagementRequest::PrepareReceiverCommit { proof } => self.accept_receiver(&context, proof, now),
            TransferManagementRequest::ReceiverReceipt { proof } => self.receiver_receipt(&context, proof, now),
        }
    }

    fn verified_ranges(&self, identity: &UnifiedTransferIdentity, context: &AuthenticatedTransferContext,
        expected_revision: u64, after_offset: Option<u64>, limit: u32) -> Result<TransferManagementResponse, CoreError> {
        let task = self.owned_task(identity, context)?;
        if task.revision != expected_revision { return Err(CoreError::Conflict); }
        if task.descriptor.direction != TransferDirection::Upload { return Err(CoreError::InvalidState); }
        let handle = self.handle(identity)?;
        let hosted = handle.lock().map_err(|_| CoreError::StorageUnavailable)?;
        if hosted.context != *context || hosted.restore_required || hosted.finish_running {
            return Err(CoreError::SourceUnavailable);
        }
        let HostedIo::Upload { sink, .. } = &hosted.io else { return Err(CoreError::SourceUnavailable); };
        self.domain_authorize(context, &task.descriptor, &hosted.binding, AuthorizationPoint::Resume)?;
        sink.qualify_resume(&task.descriptor, &task.staging_id, context)?;
        // Sink qualification releases its own A1/file locks before the journal
        // takes FOR SHARE. The post-check is a fresh current-authority check.
        let page = self.journal.verified_canonical_chunks_page(identity, &context.actor,
            expected_revision, after_offset, limit)?.ok_or(CoreError::Conflict)?;
        sink.qualify_resume(&task.descriptor, &task.staging_id, context)?;
        self.domain_authorize(context, &task.descriptor, &hosted.binding, AuthorizationPoint::Resume)?;
        if self.owned_task(identity, context)?.revision != expected_revision { return Err(CoreError::Conflict); }
        Ok(TransferManagementResponse::VerifiedRanges { page })
    }

    fn enqueue(self: &Arc<Self>, session: &ServerSessionEstablished, context: AuthenticatedTransferContext,
        request: TransferEnqueueRequest, now: u64) -> Result<TransferManagementResponse, CoreError> {
        let mut identity = yichen_contracts::canonical_transfer_identity(&self.source_id, &context.actor,
            &request.operation_id).map_err(|_| CoreError::InvalidContract)?;
        let request_sha256 = fingerprint(&request)?;
        if let Some(original) = self.journal.canonical_task_by_operation(&identity)? {
            if original.actor != context.actor || original.request_sha256 != request_sha256 { return Err(CoreError::Conflict); }
            // The accepted original ID wins over any later caller derivation.
            identity = original.descriptor.identity;
        }
        let _wake = self.maintenance.wake_after_intake();
        let reservation = self.reserve_intake(&identity, &context.actor, &request_sha256)?;
        // Only this original operation is serialized. Native/PG and effects
        // never hold the map lock; a lost ACK still resolves the original task.
        let _intake = reservation.lock()?;
        if matches!(&request.resource, TransferResourceRequest::ComponentUserDataDownload { .. }
            | TransferResourceRequest::ComponentUserDataAtomicReplaceUpload { .. }) {
            return self.enqueue_userdata(session, context, request, identity, request_sha256, now);
        }
        if let Some(task) = self.journal.canonical_task_by_operation(&identity)? {
            if task.descriptor.identity != identity || task.actor != context.actor
                || task.request_sha256 != request_sha256 { return Err(CoreError::Conflict); }
            if task.receiver_acceptance.is_some() || terminal(task.progress.state)
                || matches!(task.progress.state, UnifiedTransferState::Paused | UnifiedTransferState::Verifying
                    | UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain) {
                return self.task_response(&task, &context);
            }
            return match self.current_binding(&task, &context) {
                Ok(bound) if matches!(&request.resource, TransferResourceRequest::AppearanceUpload { .. })
                    && bound != context => self.task_response(&task, &context),
                Ok(bound) => self.ticket_response(&task, &bound, now, true),
                // The accepted fact is still this operation. The existing
                // caller queries it, then renews/reopens only its original IO.
                Err(_) => self.task_response(&task, &context),
            };
        }
        let mut personal_source=None;
        let purpose = match &request.resource {
            TransferResourceRequest::PersonalAppearanceDownload {source_ref,content_version,asset_id,..}=>{
                let host=self.host()?;
                let remote=RemoteCapabilitySession::from_established(session,&self.source_id,&session.session_id).map_err(|_|CoreError::AuthorizationDenied)?;
                let (source,binding)=host.capability_adapters.transfer_personal_appearance_host(&remote,source_ref,content_version,asset_id,now)
                    .map_err(|_|CoreError::AuthorizationDenied)?;
                personal_source=Some(Arc::new(source));Some(CanonicalTransferPurpose::PersonalAppearance(binding))
            }
            TransferResourceRequest::ComponentAssetUpload { component_id, instance_id, asset_id, .. } =>
                Some(CanonicalTransferPurpose::ComponentAssetUpload(ComponentAssetBinding {
                    contract_version: 1, host_owner_person_id: self.scope.native.owner_person_id.clone(),
                    host_personal_workspace_id: self.scope.native.personal_workspace_id.clone(),
                    component_id: component_id.clone(), originating_instance_id: instance_id.clone(), asset_id: asset_id.clone(),
                })),
            _ => None,
        };
        self.journal.check_canonical_intake_with_purpose(&identity, &context.actor, &request_sha256, purpose.as_ref())?;
        let expires = now.checked_add(TASK_LIFETIME_MS).ok_or(CoreError::LimitExceeded)?;
        let mut descriptor = UnifiedTransferDescriptor {
            identity, direction: TransferDirection::Download,
            source: TransferObjectRef { domain: "pending".into(), object_id: "pending".into(), version: "pending".into(), binding_generation: 1 },
            sink: TransferObjectRef { domain: "pending".into(), object_id: "pending".into(), version: "pending".into(), binding_generation: 1 },
            total_bytes: 0, chunk_bytes: request.chunk_bytes,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None,
        };
        let (binding, io, staging, receiver) = match request.resource {
            TransferResourceRequest::ComponentAssetUpload { component_id, instance_id, client_session_id,
                asset_id, display_name, source, total_bytes } => {
                descriptor.direction = TransferDirection::Upload;
                descriptor.source = source.clone();
                descriptor.total_bytes = total_bytes;
                let purpose = purpose.as_ref().ok_or(CoreError::Conflict)?;
                let host = self.host()?;
                let service = host.remote_components.as_ref().ok_or(CoreError::SourceUnavailable)?;
                let shared = SharedMemberContext::from_authenticated_session(self.source_id.clone(), session.session_id.clone())
                    .map_err(auth_error)?;
                let permission = format!("component:{component_id}:use");
                self.authorization.with_shared_effect_if_active(&shared, Some(&permission), now,
                    || Ok::<(), CoreError>(())).map_err(effect_error)?;
                crate::remote_component_ports::with_captured_ports(&self.app, &self.scope, |ports| {
                    let call = service.prepare_component_file_call(ports, session, &component_id,
                        &instance_id, &client_session_id, now)?;
                    Ok((|| {
                        let previous = self.journal.canonical_intake_preparation(&descriptor.identity,
                            &context.actor, &request_sha256, purpose)?;
                        let prepared = match previous {
                            Some(facts) => {
                                let saved = facts.preparation.ok_or(CoreError::EffectUncertain)?;
                                if saved.descriptor.source != source || saved.descriptor.total_bytes != total_bytes
                                    || saved.descriptor.chunk_bytes != descriptor.chunk_bytes { return Err(CoreError::Conflict); }
                                descriptor = saved.descriptor;
                                crate::remote_component_file_assets::resume_prepared_receiver(&self.app, &call,
                                    &descriptor, &saved.staging_id, purpose, &display_name)?
                            }
                            None => {
                                self.journal.claim_canonical_intake_with_purpose(&descriptor.identity, &context.actor,
                                    &request_sha256, Some(purpose))?;
                                let prepared = crate::remote_component_file_assets::prepare_receiver(&self.app,
                                    &call, &descriptor.identity, &asset_id, &display_name, total_bytes)?;
                                descriptor.sink = prepared.object().clone();
                                if purpose != &CanonicalTransferPurpose::ComponentAssetUpload(prepared.binding().clone()) {
                                    return Err(CoreError::EffectUncertain);
                                }
                                self.journal.record_canonical_intake_preparation(&descriptor.identity, &context.actor,
                                    &request_sha256, purpose, &CanonicalTransferPreparation {
                                        descriptor: descriptor.clone(), staging_id: prepared.staging_id().to_owned(),
                                    }).map_err(|_| CoreError::EffectUncertain)?;
                                prepared
                            }
                        };
                        let staging = prepared.staging_id().to_owned();
                        let binding = DomainBinding::ComponentAsset(prepared.binding().clone());
                        let guard = self.guard(&binding);
                        let sink = prepared.bind(descriptor.clone(), context.clone(), guard.clone())
                            .map_err(|_| CoreError::EffectUncertain)?;
                        let mut persisted = PersistedTransferSession::enqueue_with_purpose(self.journal.clone(),
                            self.scheduler.clone(), descriptor.clone(), context.clone(), &request_sha256, None, Some(purpose),
                            staging.clone(), expires, now, CoreLimits::default(), guard.as_ref(),
                            TaskVisibility::Shared, Some(&display_name)).map_err(|_| CoreError::EffectUncertain)?;
                        persisted.admit(now, guard.as_ref()).map_err(|_| CoreError::EffectUncertain)?;
                        call.finish(now).map_err(|_| CoreError::EffectUncertain)?;
                        Ok((binding, HostedIo::Upload { session: persisted, sink: HostedUploadSink::Domain(Box::new(sink)) }, staging, None))
                    })())
                }).map_err(|_| CoreError::AuthorizationDenied)??
            }
            TransferResourceRequest::FileDownload { entry_ref, expected_revision, receiver } => {
                if receiver.device_id != session.device_id { return Err(CoreError::AuthorizationDenied); }
                let domain = self.file_domain(session, &context)?;
                let (source, checkpoint) = match domain.manager.lookup_published_source_preparation(&domain.actor,
                    &context, &descriptor.identity, &request_sha256) {
                    Ok(checkpoint) => {
                        let original = checkpoint.descriptor();
                        if original.sink != receiver.destination || original.chunk_bytes != request.chunk_bytes {
                            return Err(CoreError::Conflict);
                        }
                        descriptor = original.clone();
                        let source = domain.manager.reopen_published_file_source(&domain.actor, &context,
                            &checkpoint, FileTransferLimits::default(), now).map_err(file_error)?;
                        self.journal.claim_canonical_intake(&descriptor.identity, &context.actor, &request_sha256)?;
                        (source, checkpoint)
                    }
                    Err(FileError::NotFound) => {
                        let source = domain.manager.transfer_source(&domain.actor, &entry_ref, &expected_revision,
                            FileTransferLimits::default(), now).map_err(file_error)?;
                        let snapshot = source.describe()?;
                        descriptor.source = snapshot.object;
                        descriptor.total_bytes = snapshot.total_bytes;
                        descriptor.sink = receiver.destination.clone();
                        self.journal.claim_canonical_intake(&descriptor.identity, &context.actor, &request_sha256)?;
                        let checkpoint = source.register_published_source_checkpoint(&context, &descriptor, &request_sha256, now)
                            .map_err(file_error)?;
                        (source, checkpoint)
                    }
                    Err(error) => return Err(file_error(error)),
                };
                let staging = format!("download-{}", descriptor.identity.transfer_id);
                (DomainBinding::File, HostedIo::FileDownload(HostedFileDownload { source: Some(source), checkpoint }), staging, Some(receiver))
            }
            TransferResourceRequest::FileUpload { parent_ref, name, overwrite, source, total_bytes } => {
                let domain = self.file_domain(session, &context)?;
                descriptor.direction = TransferDirection::Upload;
                descriptor.source = source;
                descriptor.total_bytes = total_bytes;
                let preparation = UploadPreparationSource { identity: descriptor.identity.clone(), actor: context.actor.clone(),
                    source: descriptor.source.clone(), total_bytes, chunk_bytes: descriptor.chunk_bytes,
                    expected_sha256: descriptor.expected_sha256.clone(), request_sha256: request_sha256.clone() };
                let mut sink = match domain.manager.lookup_upload_preparation(&domain.actor, &request.operation_id) {
                    Ok(original) => {
                        if original.source != preparation || original.name != name { return Err(CoreError::Conflict); }
                        // Lookup rechecks the original current root/A1 facts;
                        // recovery does not require its expired RAM parent ref.
                        self.journal.claim_canonical_intake(&descriptor.identity, &context.actor, &request_sha256)?;
                        match original.state {
                            DownloadPreparationState::Prepared => domain.manager.reopen_upload_preparation(&domain.actor,
                                &request.operation_id, &preparation).map_err(file_error)?,
                            DownloadPreparationState::Bound => {
                                let bound = original.descriptor.as_ref().ok_or(CoreError::Conflict)?;
                                domain.manager.resume_transfer_sink(&domain.actor, &original.staging_id, bound).map_err(file_error)?
                            }
                            _ => return Err(CoreError::EffectUncertain),
                        }
                    }
                    Err(FileError::NotFound) => {
                        domain.manager.qualify_upload_preparation(&domain.actor, &parent_ref, &name,
                            overwrite.as_ref().map(|target| (target.entry_ref.as_str(), target.expected_revision.as_str())),
                            total_bytes, FileTransferLimits::default(), now).map_err(file_error)?;
                        self.journal.claim_canonical_intake(&descriptor.identity, &context.actor, &request_sha256)?;
                        domain.manager.prepare_upload_receiver(&domain.actor, &parent_ref, &name,
                            overwrite.as_ref().map(|target| (target.entry_ref.as_str(), target.expected_revision.as_str())),
                            &request.operation_id, &preparation, FileTransferLimits::default(), now).map_err(file_error)?
                    }
                    Err(error) => return Err(file_error(error)),
                };
                descriptor.sink = sink.sink_object().clone();
                sink.bind_descriptor(&descriptor).map_err(file_error)?;
                let staging = sink.staging_id().to_owned();
                let binding = DomainBinding::File;
                let guard = self.guard(&binding);
                let mut persisted = PersistedTransferSession::enqueue(self.journal.clone(), self.scheduler.clone(),
                    descriptor.clone(), context.clone(), &request_sha256, None, staging.clone(), expires, now,
                    CoreLimits::default(), guard.as_ref(), TaskVisibility::Shared, None)?;
                persisted.admit(now, guard.as_ref())?;
                (binding, HostedIo::Upload { session: persisted, sink: HostedUploadSink::Domain(Box::new(sink)) }, staging, None)
            }
            TransferResourceRequest::AppearanceDownload { member_id, version, asset_id, receiver } => {
                if receiver.device_id != session.device_id { return Err(CoreError::AuthorizationDenied); }
                let host = self.host()?;
                let remote = RemoteCapabilitySession::from_established(session, &self.source_id, &session.session_id)
                    .map_err(|_| CoreError::AuthorizationDenied)?;
                let (appearance, manifest, person, owner_member) = host.capability_adapters
                    .transfer_appearance_host(&remote, &member_id, &version, false, now).map_err(|_| CoreError::AuthorizationDenied)?;
                let asset = manifest.asset(&asset_id).map_err(|_| CoreError::Conflict)?;
                descriptor.source = TransferObjectRef { domain: "pixel.appearance".into(),
                    object_id: fingerprint(&(&self.source_id, &member_id, &version, &asset_id))?,
                    version: asset.sha256.clone(), binding_generation: 1 };
                descriptor.sink = receiver.destination.clone();
                descriptor.total_bytes = asset.byte_length;
                descriptor.expected_sha256 = Some(asset.sha256.clone());
                self.journal.claim_canonical_intake(&descriptor.identity, &context.actor, &request_sha256)?;
                let source = appearance.transfer_asset_source(&self.source_id, &member_id, &person, &owner_member,
                    &version, &asset_id, descriptor.source.clone())?;
                let source_binding = AppearancePublishedSourceBinding { member: member_id.clone(), version: version.clone(),
                    asset: asset.clone(), owner_member: owner_member.clone(), native_device: self.scope.native.device_id.clone(),
                    storage_owner: self.scope.native.personal_workspace_id.clone() };
                let binding = DomainBinding::Appearance { member: member_id, version, asset: asset_id, owner_member };
                appearance.cache.register_appearance_source_checkpoint(&descriptor, &context, &request_sha256,
                    &source_binding, source.as_ref(), self.guard(&binding).as_ref(), now)?;
                let staging = format!("download-{}", descriptor.identity.transfer_id);
                (binding, HostedIo::AppearanceDownload(Some(source)), staging, Some(receiver))
            }
            TransferResourceRequest::PersonalAppearanceDownload {receiver,..}=>{
                if receiver.device_id!=session.device_id{return Err(CoreError::AuthorizationDenied);}
                let Some(CanonicalTransferPurpose::PersonalAppearance(appearance))=&purpose else{return Err(CoreError::Conflict);};
                let source=personal_source.take().ok_or(CoreError::Conflict)?;
                descriptor.source=appearance.object().map_err(|_|CoreError::InvalidContract)?;
                descriptor.sink=receiver.destination.clone();descriptor.total_bytes=appearance.asset.byte_length;
                descriptor.expected_sha256=Some(appearance.asset.sha256.clone());
                let binding=DomainBinding::PersonalAppearance {binding:appearance.clone(),source:source.clone()};
                self.domain_authorize(&context,&descriptor,&binding,AuthorizationPoint::Enqueue)?;
                self.journal.claim_canonical_intake_with_purpose(&descriptor.identity,&context.actor,&request_sha256,purpose.as_ref())?;
                let bytes=source.source(appearance)?;
                source.register_checkpoint(&descriptor,&context,&request_sha256,appearance,bytes.as_ref(),self.guard(&binding).as_ref(),now)?;
                (binding,HostedIo::AppearanceDownload(Some(bytes)),format!("download-{}",descriptor.identity.transfer_id),Some(receiver))
            }
            TransferResourceRequest::AppearanceUpload { version, asset_id, source } => {
                let host = self.host()?;
                let remote = RemoteCapabilitySession::from_established(session, &self.source_id, &session.session_id)
                    .map_err(|_| CoreError::AuthorizationDenied)?;
                let (appearance, manifest, _, owner_member) = host.capability_adapters
                    .transfer_appearance_host(&remote, &session.member_id, &version, true, now).map_err(|_| CoreError::AuthorizationDenied)?;
                let asset = manifest.asset(&asset_id).map_err(|_| CoreError::Conflict)?;
                if source.domain != "pixel.appearance" || source.version != asset.sha256 { return Err(CoreError::Conflict); }
                descriptor.direction = TransferDirection::Upload;
                descriptor.source = source;
                descriptor.total_bytes = asset.byte_length;
                descriptor.expected_sha256 = Some(asset.sha256.clone());
                let binding = DomainBinding::Appearance { member: session.member_id.clone(), version: version.clone(), asset: asset_id.clone(), owner_member };
                self.domain_authorize(&context, &descriptor, &binding, AuthorizationPoint::Enqueue)?;
                self.journal.claim_canonical_intake(&descriptor.identity, &context.actor, &request_sha256)?;
                let cache = Arc::new(appearance.cache);
                let preparation = AppearanceUploadPreparationSource { identity: descriptor.identity.clone(), actor: context.actor.clone(),
                    source: descriptor.source.clone(), total_bytes: descriptor.total_bytes, chunk_bytes: descriptor.chunk_bytes,
                    expected_sha256: asset.sha256.clone(), request_sha256: request_sha256.clone() };
                let prepared = cache.prepare_upload_asset(&preparation, &session.member_id, &version, &asset_id,
                    &self.scope.native.device_id, &self.scope.native.personal_workspace_id, now)?;
                descriptor.sink = prepared.object.clone();
                let staging = prepared.staging_id.clone();
                let guard = self.guard(&binding);
                let sink = prepared.bind(descriptor.clone(), context.clone(), guard.clone())?
                    .with_commit_fence(Arc::new(CurrentAppearanceFence { runtime: Arc::downgrade(self), binding: binding.clone() }));
                let mut persisted = PersistedTransferSession::enqueue(self.journal.clone(), self.scheduler.clone(),
                    descriptor.clone(), context.clone(), &request_sha256, None, staging.clone(), expires, now,
                    CoreLimits::default(), guard.as_ref(), TaskVisibility::Shared, None)?;
                persisted.admit(now, guard.as_ref())?;
                (binding, HostedIo::Upload { session: persisted, sink: HostedUploadSink::Domain(Box::new(sink)) }, staging, None)
            }
            TransferResourceRequest::ComponentUserDataDownload { .. }
            | TransferResourceRequest::ComponentUserDataAtomicReplaceUpload { .. }
            | TransferResourceRequest::ConversationMediaUpload { .. }
            | TransferResourceRequest::ConversationMediaDownload { .. }
            | TransferResourceRequest::FrameworkConversationMediaDownload { .. }
            | TransferResourceRequest::ConversationFileUpload { .. }
            | TransferResourceRequest::ConversationFileDownload { .. }
            | TransferResourceRequest::PersonalAppearanceUpload { .. } => return Err(CoreError::InvalidContract),
        };
        if descriptor.direction == TransferDirection::Download {
            let guard = self.guard(&binding);
            let mut persisted = PersistedTransferSession::enqueue_with_purpose(self.journal.clone(), self.scheduler.clone(),
                descriptor.clone(), context.clone(), &request_sha256, receiver.as_ref(),purpose.as_ref(), staging, expires, now,
                CoreLimits::default(), guard.as_ref(), TaskVisibility::Shared, None)?;
            persisted.admit(now, guard.as_ref())?;
        }
        self.tasks.insert(descriptor.identity.transfer_id.clone(), Arc::new(HostedTaskHandle::new(HostedTask {
            identity: descriptor.identity.clone(), context: context.clone(), binding, io, restore_required: false, finish_running: false,
        }, &self.maintenance)))?;
        let task = self.owned_task(&descriptor.identity, &context)?;
        #[cfg(test)]
        {
            let gate = self.initial_ticket_gate.lock().unwrap().clone();
            if let Some(gate) = gate { gate.pause_once(&descriptor.identity.idempotency_key, None); }
        }
        let current = match self.current_binding(&task, &context) {
            Ok(current) => current,
            Err(_) => {
                if let Ok(handle) = self.handle(&task.descriptor.identity) {
                    lifecycle::release_unissued_ticket_io(&handle, &task.descriptor.identity, &context);
                }
                // The original admission already committed. No ticket or new
                // effect is issued, and recovery must retain this operation.
                return Err(CoreError::EffectUncertain);
            }
        };
        self.ticket_response(&task, &current, now, true)
    }

    fn ticket_response(&self, task: &CanonicalTransferTask, context: &AuthenticatedTransferContext, now: u64, enqueued: bool)
        -> Result<TransferManagementResponse, CoreError> {
        let expiry = now.saturating_add(TICKET_LIFETIME_MS).min(task.expires_at_unix_ms);
        let (bearer, grant) = self.journal.create_task_ticket(&task.descriptor.identity, context, expiry, now)?;
        let binding = TransferTaskBinding { descriptor: task.descriptor.clone(), context: context.clone(), expires_at_unix_ms: task.expires_at_unix_ms };
        let ticket = TransferTaskTicket { ticket_id: grant.ticket_id, bearer: RemoteRegistrationSecret::new(bearer)
            .map_err(|_| CoreError::InvalidContract)?, expires_at_unix_ms: expiry };
        if enqueued { Ok(TransferManagementResponse::Enqueued { binding, ticket, task: self.status(task, context)? }) }
        else { Ok(TransferManagementResponse::Ticket { binding, ticket }) }
    }

    fn current_binding(&self, task: &CanonicalTransferTask, current: &AuthenticatedTransferContext)
        -> Result<AuthenticatedTransferContext, CoreError> {
        let handle = self.handle(&task.descriptor.identity)?;
        let hosted = handle.lock().map_err(|_| CoreError::StorageUnavailable)?;
        if hosted.restore_required || matches!(&hosted.io, HostedIo::UploadUnavailable) { return Err(CoreError::SourceUnavailable); }
        // Ticket renewal never resumes or silently rebinds a paused task.
        self.qualify(&hosted.context)?;
        if hosted.context.actor != current.actor { return Err(CoreError::AuthorizationDenied); }
        self.domain_authorize(&hosted.context, &task.descriptor, &hosted.binding,
            if task.progress.state == UnifiedTransferState::Paused { AuthorizationPoint::Resume } else { AuthorizationPoint::ReadSource })?;
        match &hosted.io {
            HostedIo::FileDownload(file) => file.source.as_ref().ok_or(CoreError::SourceUnavailable)?
                .qualify_current_read(&task.descriptor.source).map_err(file_error)?,
            HostedIo::AppearanceDownload(source) => {
                let snapshot = source.as_ref().ok_or(CoreError::SourceUnavailable)?.describe()?;
                if snapshot.object != task.descriptor.source || snapshot.total_bytes != task.descriptor.total_bytes {
                    return Err(CoreError::Conflict);
                }
            }
            HostedIo::UserDataDownload(source) => userdata::qualify_source(
                source.as_ref().ok_or(CoreError::SourceUnavailable)?, &task.descriptor)?,
            HostedIo::Upload { sink, .. } => {
                if task.progress.state == UnifiedTransferState::Paused {
                    sink.qualify_resume(&task.descriptor, &task.staging_id, &hosted.context)?;
                } else {
                    sink.qualify_current_write(&task.descriptor, &task.staging_id, &hosted.context)?;
                }
            }
            HostedIo::UploadUnavailable | HostedIo::LocalFileMoveUnavailable => return Err(CoreError::SourceUnavailable),
            HostedIo::LocalFileMove(_) => return Err(CoreError::InvalidState),
        }
        self.domain_authorize(&hosted.context, &task.descriptor, &hosted.binding,
            if task.progress.state == UnifiedTransferState::Paused { AuthorizationPoint::Resume } else { AuthorizationPoint::ReadSource })?;
        Ok(hosted.context.clone())
    }

    fn task_response(&self, task: &CanonicalTransferTask, context: &AuthenticatedTransferContext)
        -> Result<TransferManagementResponse, CoreError> {
        if terminal(task.progress.state) && let Ok(handle) = self.handle(&task.descriptor.identity) {
            if handle.request_terminal_release() { self.maintenance.note_returned_io(); }
        }
        Ok(TransferManagementResponse::Task { task: self.status(task, context)?,
            acceptance: task.receiver_acceptance.clone(), receipt: task.receipt.clone() })
    }

    fn status(&self, task: &CanonicalTransferTask, viewer: &AuthenticatedTransferContext) -> Result<TransferTaskStatus, CoreError> {
        let (session, now) = self.qualify(viewer)?;
        if !ServerContentProfile::for_device(session.device_type)
            .permits_transfer_task(&task.descriptor, task.purpose.as_ref(), &task.actor, &viewer.actor) {
            return Err(CoreError::AuthorizationDenied);
        }
        let own = task.actor == viewer.actor;
        let category = if task.descriptor.source.domain == "pixel.appearance" || task.descriptor.sink.domain == "pixel.appearance" {
            TransferTaskCategory::Appearance
        } else { TransferTaskCategory::File };
        let mut name = None;
        let handle = self.handle(&task.descriptor.identity).ok();
        if let Some(hosted) = handle.as_ref().and_then(|handle| handle.try_lock().ok()) {
            match &hosted.io {
                HostedIo::FileDownload(download) => {
                    let domain = self.file_domain(&session, viewer)?;
                    if let Some(source) = &download.source {
                        if let Ok(current_name) = source.visible_display_name_for(&domain.actor) { name = Some(current_name); }
                        else if !own { return Err(CoreError::AuthorizationDenied); }
                    } else if !own { return Err(CoreError::AuthorizationDenied); }
                }
                HostedIo::AppearanceDownload(_) | HostedIo::UserDataDownload(_) | HostedIo::Upload { .. }
                | HostedIo::UploadUnavailable | HostedIo::LocalFileMove(_) | HostedIo::LocalFileMoveUnavailable => {
                    if !own {
                        let DomainBinding::Appearance { member, version, asset, owner_member } = &hosted.binding else { return Err(CoreError::AuthorizationDenied); };
                        let host = self.host()?;
                        if !host.session_store.session_has_capability(&session.session_id, "pixel_room.asset.read", now).map_err(|_| CoreError::Revoked)? { return Err(CoreError::AuthorizationDenied); }
                        let remote = RemoteCapabilitySession::from_established(&session, &self.source_id, &session.session_id).map_err(|_| CoreError::AuthorizationDenied)?;
                        let (_, manifest, _, owner) = host.capability_adapters.transfer_appearance_host(&remote, member, version, false, now).map_err(|_| CoreError::AuthorizationDenied)?;
                        if &owner != owner_member || manifest.asset(asset).map_err(|_| CoreError::Conflict)?.sha256 != task.descriptor.source.version { return Err(CoreError::Conflict); }
                    }
                }
            }
        } else if !own { return Err(CoreError::AuthorizationDenied); }
        // Until a sink exposes the intended public target's metadata, uploads
        // are visible only to their actor; a stage name never becomes a name.
        if !own && task.descriptor.direction == TransferDirection::Upload { return Err(CoreError::AuthorizationDenied); }
        let shared = SharedMemberContext::from_authenticated_session(self.source_id.clone(), session.session_id.clone()).map_err(auth_error)?;
        let owner = match self.authorization.file_authorization_snapshot(&shared, &session.member_id, &session.device_id, now) {
            Ok((authorization, catalog)) => if catalog.permits(&authorization.snapshot, SERVER_TRANSFER_VIEW_OWNER) {
                match &task.actor { TransferActor::ServerMember { member_id, .. } => Some(TransferTaskOwner { member_id: member_id.clone(), display_name: None }), _ => None }
            } else { None },
            Err(ServerAuthorizationError::NotInitialized) if own => None,
            Err(error) => return Err(auth_error(error)),
        };
        Ok(TransferTaskStatus { identity: task.descriptor.identity.clone(), category, direction: task.descriptor.direction,
            state: task.progress.state, total_bytes: task.descriptor.total_bytes, verified_bytes: task.progress.verified_bytes,
            sent_bytes: task.sent_bytes, accepted_sequence: task.accepted_sequence, revision: task.revision,
            display_name: name, owner, can_cancel: own && task.descriptor.direction == TransferDirection::Download
                && PersistedTransferSession::task_can_cancel(task), error: None })
    }

    fn pause_task(&self, identity: &UnifiedTransferIdentity, context: &AuthenticatedTransferContext,
        revision: u64, now: u64) -> Result<TransferManagementResponse, CoreError> {
        let task = self.owned_task(identity, context)?;
        if task.progress.state == UnifiedTransferState::Paused { return self.task_response(&task, context); }
        if task.revision != revision || !cancellable(&task) { return Err(CoreError::Conflict); }
        let mut progress = task.progress.clone(); progress.state = UnifiedTransferState::Paused;
        let updated = self.journal.save_canonical_task(identity, &progress, revision, task.sent_bytes, None, None, now)?;
        self.finish_controlled_task_io(&updated)?;
        self.task_response(&updated, context)
    }

    fn cancel_download_task(&self, identity: &UnifiedTransferIdentity, context: &AuthenticatedTransferContext,
        revision: u64, now: u64) -> Result<TransferManagementResponse, CoreError> {
        let task = self.owned_task(identity, context)?;
        if task.descriptor.direction != TransferDirection::Download { return Err(CoreError::AuthorizationDenied); }
        let updated = if task.progress.state == UnifiedTransferState::Cancelled {
            if revision.checked_add(1) != Some(task.revision) || task.receipt.is_some()
                || task.receiver_acceptance.is_some() || task.terminal_reason.is_some() {
                return Err(CoreError::Conflict);
            }
            task
        } else {
            if task.revision != revision || !PersistedTransferSession::task_can_cancel(&task) {
                return Err(CoreError::Conflict);
            }
            let journal: &dyn yichen_transfer::CanonicalTaskJournal = self.journal.as_ref();
            #[cfg(test)]
            let injected = held_sink_fixture::cancellation_journal(self, identity)?;
            #[cfg(test)]
            let journal = injected.as_deref().unwrap_or(journal);
            match PersistedTransferSession::cancel_persisted_task(journal, &task, context, now) {
                Ok(updated) => updated,
                Err(CoreError::EffectUncertain) => {
                    if let Ok(Some(actual)) = journal.task(identity)
                        && PersistedTransferSession::is_persisted_cancellation_of(&actual, &task) {
                        let _ = self.finish_controlled_task_io(&actual);
                    }
                    // A successful readback may enable cleanup, never change
                    // the first mutation's lost acknowledgement into success.
                    return Err(CoreError::EffectUncertain);
                }
                Err(error) => return Err(error),
            }
        };
        self.finish_controlled_task_io(&updated).map_err(|_| CoreError::EffectUncertain)?;
        self.task_response(&updated, context).map_err(|_| CoreError::EffectUncertain)
    }

    fn finish_controlled_task_io(&self, task: &CanonicalTransferTask) -> Result<(), CoreError> {
        let identity = &task.descriptor.identity;
        self.journal.revoke_task_tickets(identity)?;
        match self.handle(identity) {
            Ok(handle) => {
                if !handle.release_requested.swap(true, std::sync::atomic::Ordering::AcqRel) {
                    self.maintenance.note_returned_io();
                }
            }
            Err(CoreError::SourceUnavailable) => self.maintenance.note_work(),
            Err(error) => return Err(error),
        }
        self.release_idle_task_io(task)
    }

    fn recover_upload_receipt(&self, task: &CanonicalTransferTask, context: &AuthenticatedTransferContext, now: u64)
        -> Result<Option<CanonicalTransferTask>, CoreError> {
        let reservation = self.reserve_intake(&task.descriptor.identity, &task.actor, &task.request_sha256)?;
        let Some(_serial) = reservation.try_lock()? else { return Ok(None); };
        let handle = match self.handle(&task.descriptor.identity) {
            Ok(handle) => Some(handle), Err(CoreError::SourceUnavailable) => None, Err(error) => return Err(error),
        };
        // A queued proxy release is not a native close acknowledgement. Only
        // the original strict open below can prove that cold recovery is safe.
        with_cold_upload_io(handle.as_deref(), ||
            self.lookup_upload_receipt(task, context)?.map(|receipt| self.record_receipt(task, &receipt, now)).transpose())
    }

    fn lookup_upload_receipt(&self, task: &CanonicalTransferTask, context: &AuthenticatedTransferContext)
        -> Result<Option<TransferCommitReceipt>, CoreError> {
        let (session, _) = self.qualify(context)?;
        let receipt = if task.descriptor.sink.domain == "system.local_file_manager" {
            let domain = self.file_domain(&session, context)?;
            domain.manager.lookup_transfer_receipt(&domain.actor, &task.descriptor, context).map_err(file_error)?
        } else if task.descriptor.sink.domain == "pixel.appearance" {
            crate::server_pixel_room_appearance::cache_for_profile(&self.scope.profile).map_err(|_| CoreError::StorageUnavailable)?
                .lookup_transfer_asset_receipt(&task.descriptor, context, &self.scope.native.personal_workspace_id)?
        } else if task.descriptor.sink.domain == "component.file_asset" {
            let Some(CanonicalTransferPurpose::ComponentAssetUpload(binding)) = &task.purpose else { return Err(CoreError::Conflict); };
            let guard = BorrowedCurrentGuard { runtime: self, binding: DomainBinding::ComponentAsset(binding.clone()) };
            crate::remote_component_file_assets::lookup_receipt(&self.app, &self.scope, task, context, &guard)?
        } else if task.descriptor.sink.domain == COMPONENT_USER_DATA_TRANSFER_DOMAIN {
            let binding = userdata::binding(task)?;
            let guard = BorrowedCurrentGuard { runtime: self, binding };
            crate::component_user_data::bulk::native::lookup_original_atomic_replace_receipt(
                &self.app, &self.scope, task, context, &guard)?
        } else { return Err(CoreError::SourceUnavailable); };
        Ok(receipt)
    }

    fn record_receipt(&self, task: &CanonicalTransferTask, receipt: &TransferCommitReceipt, now: u64) -> Result<CanonicalTransferTask, CoreError> {
        let mut progress = task.progress.clone(); progress.state = UnifiedTransferState::Completed;
        match self.journal.save_canonical_task(&task.descriptor.identity, &progress, task.revision, task.sent_bytes, None, Some(receipt), now) {
            Ok(task) => Ok(task),
            Err(CoreError::Conflict) => {
                let current = self.journal.canonical_task(&task.descriptor.identity)?.ok_or(CoreError::Conflict)?;
                if current.receipt.as_ref() == Some(receipt) { Ok(current) } else { Err(CoreError::Conflict) }
            }
            Err(_) => Err(CoreError::EffectUncertain),
        }
    }

    fn restore_upload(self: &Arc<Self>, session: &ServerSessionEstablished, context: &AuthenticatedTransferContext,
        task: &CanonicalTransferTask, expected_binding: Option<&DomainBinding>, now: u64,
        resume_admitted: bool,
        verification_lease: Option<Arc<Mutex<CanonicalTransferWorkerLease>>>) -> Result<HostedTask, CoreError> {
        if task.descriptor.direction != TransferDirection::Upload || task.receiver_acceptance.is_some()
            || !(matches!(task.progress.state, UnifiedTransferState::Paused | UnifiedTransferState::Disconnected)
                || matches!(task.progress.state, UnifiedTransferState::Admitted | UnifiedTransferState::Transferring) && resume_admitted
                || task.progress.state == UnifiedTransferState::Verifying && verification_lease.is_some()) {
            return Err(CoreError::InvalidState);
        }
        let (binding, mut sink): (DomainBinding, HostedUploadSink) = if task.descriptor.sink.domain == "system.local_file_manager" {
            let domain = self.file_domain(session, context)?;
            if verification_lease.is_some() && domain.manager.transfer_has_effect_intent(&domain.actor, &task.descriptor, context)
                .map_err(file_error)? { return Err(CoreError::EffectUncertain); }
            let sink = domain.manager.resume_transfer_sink(&domain.actor, &task.staging_id, &task.descriptor).map_err(file_error)?;
            (DomainBinding::File, HostedUploadSink::Domain(Box::new(sink)))
        } else if task.descriptor.sink.domain == "pixel.appearance" {
            let cache = Arc::new(crate::server_pixel_room_appearance::cache_for_profile(&self.scope.profile).map_err(|_| CoreError::StorageUnavailable)?);
            let (member, version, asset) = cache.transfer_asset_binding(&task.staging_id, &task.descriptor, &task.actor)?;
            let host = self.host()?;
            let remote = RemoteCapabilitySession::from_established(session, &self.source_id, &session.session_id).map_err(|_| CoreError::AuthorizationDenied)?;
            let (_, _, _, owner_member) = host.capability_adapters.transfer_appearance_host(&remote, &member, &version, true, now).map_err(|_| CoreError::AuthorizationDenied)?;
            let binding = DomainBinding::Appearance { member, version, asset, owner_member };
            let sink = cache.resume_transfer_asset(&task.staging_id, task.descriptor.clone(), context.clone(),
                &self.scope.native.device_id, &self.scope.native.personal_workspace_id, self.guard(&binding))?
                .with_commit_fence(Arc::new(CurrentAppearanceFence { runtime: Arc::downgrade(self), binding: binding.clone() }));
            (binding, HostedUploadSink::Domain(Box::new(sink)))
        } else if task.descriptor.sink.domain == "component.file_asset" {
            let Some(CanonicalTransferPurpose::ComponentAssetUpload(binding)) = &task.purpose else { return Err(CoreError::Conflict); };
            let binding = DomainBinding::ComponentAsset(binding.clone());
            let sink = crate::remote_component_file_assets::resume_receiver(&self.app, &self.scope,
                task, context, self.guard(&binding))?;
            (binding, HostedUploadSink::Domain(Box::new(sink)))
        } else if task.descriptor.sink.domain == COMPONENT_USER_DATA_TRANSFER_DOMAIN {
            let binding = userdata::binding(task)?;
            let prepared = crate::component_user_data::bulk::native::resume_original_atomic_replace_receiver(
                &self.app, &self.scope, task, context, self.guard(&binding))?;
            let (_, sink) = prepared.bind(task.descriptor.clone(), context.clone(), self.guard(&binding))?;
            (binding, HostedUploadSink::UserData(sink))
        } else { return Err(CoreError::SourceUnavailable); };
        if expected_binding.is_some_and(|expected| *expected != binding) { return Err(CoreError::Conflict); }
        let renew_lease = verification_lease.is_none();
        let guard: Arc<dyn AuthorizationGuard + Send + Sync> = match verification_lease {
            Some(lease) => Arc::new(VerificationGuard { current: self.guard(&binding), lease }),
            None => self.guard(&binding),
        };
        let task = self.prepare_upload_resume_lease(task, context, sink.as_ref(), guard.as_ref(), now, renew_lease)?;
        let source = DeclaredUploadSource(SourceSnapshot { object: task.descriptor.source.clone(), total_bytes: task.descriptor.total_bytes });
        let journal = self.journal.clone();
        #[cfg(test)]
        let journal = held_sink_fixture::restoration_journal(self, &task.descriptor.identity, journal)?;
        let persisted = PersistedTransferSession::restore(journal, self.scheduler.clone(), &task.descriptor.identity,
            context.clone(), now, CoreLimits::default(), guard.as_ref(), &source, sink.as_mut())?;
        Ok(HostedTask { identity: task.descriptor.identity.clone(), context: context.clone(), binding,
            io: HostedIo::Upload { session: persisted, sink }, restore_required: false, finish_running: false })
    }

    fn restore_hosted_upload(self: &Arc<Self>, hosted: &mut HostedTask, session: &ServerSessionEstablished,
        context: &AuthenticatedTransferContext, task: &CanonicalTransferTask, now: u64,
        verification_lease: Option<Arc<Mutex<CanonicalTransferWorkerLease>>>) -> Result<(), CoreError> {
        if hosted.finish_running || hosted.identity != task.descriptor.identity { return Err(CoreError::Conflict); }
        match &hosted.io {
            HostedIo::Upload { session, .. } => {
                if session.task().descriptor != task.descriptor || session.task().staging_id != task.staging_id {
                    return Err(CoreError::Conflict);
                }
            }
            HostedIo::UploadUnavailable => {}
            _ => return Err(CoreError::Conflict),
        }
        hosted.restore_required = true;
        if hosted.context == *context
            && let HostedIo::Upload { session: held, sink } = &mut hosted.io {
            if verification_lease.is_some() && task.descriptor.sink.domain == "system.local_file_manager" {
                let domain = self.file_domain(session, context)?;
                if domain.manager.transfer_has_effect_intent(&domain.actor, &task.descriptor, context).map_err(file_error)? {
                    return Err(CoreError::EffectUncertain);
                }
            }
            let renew_lease = verification_lease.is_none();
            let guard: Arc<dyn AuthorizationGuard + Send + Sync> = match verification_lease {
                Some(lease) => Arc::new(VerificationGuard { current: self.guard(&hosted.binding), lease }),
                None => self.guard(&hosted.binding),
            };
            let task = self.prepare_upload_resume_lease(task, context, sink.as_ref(), guard.as_ref(), now, renew_lease)?;
            let source = DeclaredUploadSource(SourceSnapshot { object: task.descriptor.source.clone(), total_bytes: task.descriptor.total_bytes });
            let journal = self.journal.clone();
            #[cfg(test)]
            let journal = held_sink_fixture::restoration_journal(self, &task.descriptor.identity, journal)?;
            let restored = PersistedTransferSession::restore(journal, self.scheduler.clone(), &task.descriptor.identity,
                context.clone(), now, CoreLimits::default(), guard.as_ref(), &source, sink.as_mut())?;
            *held = restored;
            hosted.restore_required = false;
            return Ok(());
        }
        let resume_admitted = matches!(task.progress.state, UnifiedTransferState::Admitted | UnifiedTransferState::Transferring);
        // Release this handle's capability under the task lock. Other Arcs see
        // unavailable IO; only a successful native open proves writer release.
        drop(std::mem::replace(&mut hosted.io, HostedIo::UploadUnavailable));
        let restored = self.restore_upload(session, context, task, Some(&hosted.binding), now, resume_admitted, verification_lease)?;
        *hosted = restored;
        Ok(())
    }

    fn resume(self: &Arc<Self>, session: &ServerSessionEstablished, context: &AuthenticatedTransferContext,
        identity: &UnifiedTransferIdentity, revision: u64, now: u64) -> Result<TransferManagementResponse, CoreError> {
        let original = self.owned_task(identity, context)?;
        let reservation = self.reserve_intake(identity, &original.actor, &original.request_sha256)?;
        let _serial = reservation.lock()?;
        let task = self.owned_task(identity, context)?;
        let resumed = task.progress.state == UnifiedTransferState::Admitted && task.revision > revision;
        let restore_needed = if resumed && task.descriptor.direction == TransferDirection::Upload {
            self.handle(identity).ok().map(|handle| {
                let hosted = handle.try_lock().map_err(|_| CoreError::Conflict)?;
                match &hosted.io {
                    HostedIo::UploadUnavailable => Ok(true),
                    HostedIo::Upload { session, .. } => {
                        let cached = session.task();
                        if cached.descriptor != task.descriptor || cached.staging_id != task.staging_id
                            || cached.actor != task.actor || cached.accepted_sequence != task.accepted_sequence
                            || cached.revision > task.revision
                            || cached.revision == task.revision && cached.progress != task.progress {
                            return Err(CoreError::Conflict);
                        }
                        if cached.receipt.is_some() || matches!(cached.progress.state,
                            UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain | UnifiedTransferState::Completed) {
                            return Err(CoreError::EffectUncertain);
                        }
                        Ok(hosted.restore_required || cached.revision < task.revision)
                    }
                    _ => Err(CoreError::Conflict),
                }
            }).transpose()?.unwrap_or(false)
        } else { false };
        if resumed && !restore_needed {
            // A lost explicit-resume ACK is a query of the same task, not a new
            // checkpoint or a second native preparation.
            return self.task_response(&task, context);
        }
        if (task.revision != revision && !(resumed && restore_needed)) || task.receiver_acceptance.is_some()
            || !(matches!(task.progress.state, UnifiedTransferState::Paused | UnifiedTransferState::Disconnected) || resumed && restore_needed) {
            return Err(CoreError::InvalidState);
        }
        if task.descriptor.direction == TransferDirection::Upload {
            let old = self.handle(identity).ok();
            let mut idle = old.as_ref().map(|handle| handle.ranges.try_idle()?.ok_or(CoreError::Conflict)).transpose()?;
            if let Some(idle) = &idle { idle.require_no_pending_loss()?; }
            if let Some(handle) = &old {
                handle.release_requested.store(true, std::sync::atomic::Ordering::Release);
                self.maintenance.note_work();
            }
            let mut hosted = old.as_ref().map(|handle| handle.lock().map_err(|_| CoreError::StorageUnavailable)).transpose()?;
            if hosted.as_ref().is_some_and(|hosted| hosted.finish_running) { return Err(CoreError::Conflict); }
            if let Some(hosted) = hosted.as_mut() {
                self.restore_hosted_upload(hosted, session, context, &task, now, None)?;
                idle.as_mut().ok_or(CoreError::Conflict)?.bind_context(context)?;
            }
            else {
                let restored = self.restore_upload(session, context, &task, None, now, false, None)?;
                self.tasks.insert(identity.transfer_id.clone(), Arc::new(HostedTaskHandle::new(restored, &self.maintenance)))?;
            }
            if let Some(handle) = &old { handle.release_requested.store(false, std::sync::atomic::Ordering::Release); }
        } else {
            let handle = self.restorable_download_handle(session, context, &task, now)?;
            let mut idle = handle.ranges.try_idle()?.ok_or(CoreError::Conflict)?;
            idle.require_no_pending_loss()?;
            handle.release_requested.store(true, std::sync::atomic::Ordering::Release);
            self.maintenance.note_work();
            let mut hosted = handle.lock().map_err(|_| CoreError::StorageUnavailable)?;
            self.restore_hosted_download(&mut hosted, session, context, &task, now)?;
            idle.bind_context(context)?;
            handle.release_requested.store(false, std::sync::atomic::Ordering::Release);
        }
        self.journal.revoke_task_tickets(identity)?;
        let updated = self.owned_task(identity, context)?;
        self.ticket_response(&updated, context, now, false)
    }

    fn renew_ticket(self: &Arc<Self>, session: &ServerSessionEstablished, identity: &UnifiedTransferIdentity,
        context: &AuthenticatedTransferContext, now: u64) -> Result<TransferManagementResponse, CoreError> {
        let task = self.owned_task(identity, context)?;
        if task.receiver_acceptance.is_some() || terminal(task.progress.state)
            || matches!(task.progress.state, UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain) {
            return self.task_response(&task, context);
        }
        if task.progress.state == UnifiedTransferState::Disconnected {
            return self.resume(session, context, identity, task.revision, now);
        }
        match self.current_binding(&task, context) {
            Ok(binding) if binding != *context
                && (matches!(&task.purpose, Some(CanonicalTransferPurpose::ComponentUserDataDownload { .. }))
                    || (task.purpose.is_none() && task.descriptor.direction == TransferDirection::Upload
                        && task.descriptor.sink.domain == "pixel.appearance")) => {},
            Ok(binding) => return self.ticket_response(&task, &binding, now, false),
            Err(error) if task.progress.state == UnifiedTransferState::Paused => return Err(error),
            Err(_) => {}
        }
        // Normal same-device session rotation is not a logical disconnect.
        self.rebind_active_task(session, context, &task, now)
    }

    fn finish_upload(self: &Arc<Self>, session: &ServerSessionEstablished, identity: &UnifiedTransferIdentity, context: &AuthenticatedTransferContext,
        revision: u64, now: u64, source_work: RegisteredSourceWork) -> Result<TransferManagementResponse, CoreError> {
        let task = self.owned_task(identity, context)?;
        if task.descriptor.direction != TransferDirection::Upload { return Err(CoreError::InvalidState); }
        if matches!(task.progress.state, UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain | UnifiedTransferState::Completed) {
            return self.task_response(&task, context);
        }
        if task.revision != revision || task.progress.verified_bytes != task.descriptor.total_bytes
            || !matches!(task.progress.state, UnifiedTransferState::Admitted | UnifiedTransferState::Transferring | UnifiedTransferState::Verifying) {
            return Err(CoreError::Conflict);
        }
        let host = self.host()?;
        let client = self.app.state::<DesktopPostgresState>()
            .connect_primary_server_database_for_authorization_scope(&self.scope, &host.license)
            .map_err(|_| CoreError::StorageUnavailable)?;
        let mut lease = CanonicalTransferWorkerLease::try_acquire(client, identity)?.ok_or(CoreError::Conflict)?;
        lease.check_connection()?;
        let lease = Arc::new(Mutex::new(lease));
        let current = self.owned_task(identity, context)?;
        if current.revision != task.revision { return self.task_response(&current, context); }
        let handle = if task.progress.state == UnifiedTransferState::Verifying {
                // A canonical intent or a domain receipt always wins over the
                // stage. The lease is not permission to replay such an effect.
                if self.lookup_upload_receipt(&task, context)?.is_some() { return Err(CoreError::EffectUncertain); }
                let old = self.handle(identity).ok();
                if let Some(old) = old {
                    let mut hosted = old.try_lock().map_err(|_| CoreError::Conflict)?;
                    self.restore_hosted_upload(&mut hosted, session, context, &task, now, Some(lease.clone()))?;
                    drop(hosted);
                    old
                } else {
                    let restored = self.restore_upload(session, context, &task, None, now, false, Some(lease.clone()))?;
                    let handle = Arc::new(HostedTaskHandle::new(restored, &self.maintenance));
                    self.tasks.insert(identity.transfer_id.clone(), handle.clone())?;
                    handle
                }
        } else {
            self.handle(identity)?
        };
        {
            let mut hosted = handle.try_lock().map_err(|_| CoreError::Conflict)?;
            if hosted.finish_running { return self.task_response(&task, context); }
            if hosted.restore_required || matches!(&hosted.io, HostedIo::UploadUnavailable) { return Err(CoreError::SourceUnavailable); }
            if hosted.context.actor != context.actor { return Err(CoreError::AuthorizationDenied); }
            hosted.finish_running = true;
        }
        let runtime = Arc::clone(self);
        let handle_for_worker = Arc::clone(&handle);
        #[cfg(test)]
        let barrier = self.verify_commit_barrier.lock().map_err(|_| CoreError::StorageUnavailable)?.take();
        #[cfg(test)]
        let (barrier, commit_barrier) = if matches!(&handle.binding,
            DomainBinding::UserData(CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(_))) {
            (None, barrier)
        } else { (barrier, None) };
        // Whole-object readback is a captured module job, never work performed
        // on a control connection or while holding a network quantum.
        let spawned = self.app.state::<DesktopInterconnectState>().spawn_owned_source_worker(source_work, move || {
            #[cfg(test)]
            if let Some(barrier) = barrier {
                let _ = barrier.entered.send(());
                let _ = barrier.release.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).recv();
            }
            let Ok(mut hosted) = handle_for_worker.lock() else { return; };
            let guard = VerificationGuard { current: runtime.guard(&hosted.binding), lease };
            let result = match &mut hosted.io {
                HostedIo::Upload { session, sink } => {
                    let source = DeclaredUploadSource(SourceSnapshot { object: session.task().descriptor.source.clone(), total_bytes: session.task().descriptor.total_bytes });
                    let mut leased_sink = VerificationSink { inner: sink.as_mut(), lease: guard.lease.clone(),
                        #[cfg(test)] commit_barrier };
                    session.verify_received(unix_ms(), &guard, &source, &mut leased_sink)
                        .and_then(|_| session.commit(unix_ms(), &guard, &source, &mut leased_sink).map(|_| ()))
                }
                _ => Err(CoreError::InvalidState),
            };
            hosted.finish_running = false;
            if let Err(error) = result {
                // A committed/uncertain intent is historical; never overwrite
                // it with a failure or turn it back into a new data stream.
                if let Ok(Some(current)) = runtime.journal.canonical_task(&hosted.identity) {
                    if !matches!(current.progress.state, UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain | UnifiedTransferState::Completed | UnifiedTransferState::Paused | UnifiedTransferState::Disconnected | UnifiedTransferState::Cancelled) {
                        let mut progress = current.progress.clone();
                        progress.state = if matches!(error, CoreError::AuthorizationDenied | CoreError::Revoked) { UnifiedTransferState::Revoked } else { UnifiedTransferState::Failed };
                        let _ = runtime.journal.save_canonical_task(&hosted.identity, &progress, current.revision, current.sent_bytes, None, None, unix_ms());
                    }
                }
            }
            drop(guard);
            drop(hosted);
            if handle_for_worker.request_terminal_release() { runtime.maintenance.note_returned_io(); }
        });
        if spawned.is_err() {
            if let Ok(mut hosted) = handle.lock() { hosted.finish_running = false; }
            return Err(CoreError::StorageUnavailable);
        }
        self.task_response(&task, context)
    }

    fn accept_receiver(self: &Arc<Self>, current: &AuthenticatedTransferContext, proof: TransferReceivedStreamProof, now: u64)
        -> Result<TransferManagementResponse, CoreError> {
        let task = self.owned_task(&proof.claims.descriptor.identity, current)?;
        if let Some(accepted) = &task.receiver_acceptance {
            if accepted.claims.descriptor != proof.claims.descriptor || accepted.claims.context.actor != proof.claims.context.actor
                || accepted.claims.receiver != proof.claims.receiver || accepted.claims.sha256 != proof.claims.sha256 { return Err(CoreError::Conflict); }
            return Ok(TransferManagementResponse::ReceiverCommitAccepted { acceptance: accepted.clone(), task: self.status(&task, current)? });
        }
        let grant = self.journal.task_ticket_binding(&proof.claims.ticket_id, now)?;
        if grant.context != proof.claims.context || grant.task.descriptor != task.descriptor { return Err(CoreError::Conflict); }
        self.qualify(&proof.claims.context)?;
        let host = self.host()?;
        let (key, key_qualified_at) = host.session_store.shared_session_device_public_key_current(&self.source_id, &proof.claims.context.session_binding)
            .map_err(|_| CoreError::AuthorizationDenied)?;
        let public_key = super::decode_identity_public_key(&key).map_err(|_| CoreError::AuthorizationDenied)?;
        verify_transfer_received_stream(&proof, &task.descriptor, &task.actor, &public_key).map_err(|_| CoreError::Integrity)?;
        let handle = self.handle(&task.descriptor.identity)?;
        let mut hosted = handle.lock().map_err(|_| CoreError::StorageUnavailable)?;
        self.domain_authorize(&proof.claims.context, &task.descriptor, &hosted.binding, AuthorizationPoint::Verify)?;
        let accepted = match &mut hosted.io {
            HostedIo::FileDownload(download) => {
                let source = download.source.as_ref().ok_or(CoreError::SourceUnavailable)?;
                let mut original_error = None;
                let result = source.with_download_acceptance(&proof.claims.context, &task.descriptor, Some(&key), || {
                    self.journal.accept_receiver_commit(&proof.claims, &proof.claims.context, task.revision, now)
                        .map_err(|error| { original_error = Some(error); FileError::StorageUnavailable })
                });
                result.map_err(|error| original_error.unwrap_or_else(|| file_error(error)))?
            }
            HostedIo::AppearanceDownload(_) => {
                if let DomainBinding::PersonalAppearance {binding,source}=&hosted.binding{
                    let shared=SharedMemberContext::from_authenticated_session(self.source_id.clone(),proof.claims.context.session_binding.clone()).map_err(auth_error)?;
                    let TransferActor::ServerMember {member_id,device_id}=&task.actor else{return Err(CoreError::AuthorizationDenied);};
                    let (qualified,_)=self.qualify(&proof.claims.context)?;
                    let remote=RemoteCapabilitySession::from_established(&qualified,&self.source_id,&proof.claims.context.session_binding)
                        .map_err(|_|CoreError::AuthorizationDenied)?;
                    let source=source.clone();let binding=binding.clone();
                    let accepted=source.with_native_source_fence(&binding,||{
                        self.authorization.with_shared_device_effect_if_active(&shared,None,member_id,device_id,&key,key_qualified_at,||{
                            host.capability_adapters.check_personal_pixel_read(&remote,unix_ms()).map_err(|_|CoreError::AuthorizationDenied)?;
                            source.with_active_version(&binding,||self.journal.accept_receiver_commit(&proof.claims,&proof.claims.context,task.revision,now))
                        }).map_err(effect_error)
                    })?;
                    let acceptance=accepted.receiver_acceptance.clone().ok_or(CoreError::EffectUncertain)?;
                    drop(hosted);
                    return Ok(TransferManagementResponse::ReceiverCommitAccepted {acceptance,task:self.status(&accepted,current)?});
                }
                let DomainBinding::Appearance { member, version, owner_member, .. } = &hosted.binding else { return Err(CoreError::Conflict); };
                let shared = SharedMemberContext::from_authenticated_session(self.source_id.clone(), proof.claims.context.session_binding.clone()).map_err(auth_error)?;
                let TransferActor::ServerMember { member_id, device_id } = &task.actor else { return Err(CoreError::AuthorizationDenied); };
                self.authorization.with_shared_device_effect_if_active(&shared, None, member_id, device_id, &key, key_qualified_at, || {
                    let accept = || self.journal.accept_receiver_commit(&proof.claims, &proof.claims.context, task.revision, now);
                    if member == owner_member {
                        crate::personal_pixel_room::with_pixel_ai_appearance_version(&self.scope.profile, &self.scope.native.owner_person_id, version, accept)
                    } else {
                        crate::server_pixel_room_appearance::cache_for_profile(&self.scope.profile).map_err(|_| CoreError::StorageUnavailable)?
                            .with_published_appearance_version(&self.source_id, member, version, accept)
                    }
                }).map_err(effect_error)?
            }
            HostedIo::UserDataDownload(source) => {
                userdata::qualify_source(source.as_ref().ok_or(CoreError::SourceUnavailable)?, &task.descriptor)?;
                let DomainBinding::UserData(purpose) = &hosted.binding else { return Err(CoreError::Conflict); };
                let captured = userdata::purpose_binding(purpose)?;
                let permission = format!("component:{}:use", captured.component_id);
                let shared = SharedMemberContext::from_authenticated_session(self.source_id.clone(),
                    proof.claims.context.session_binding.clone()).map_err(auth_error)?;
                let TransferActor::ServerMember { member_id, device_id } = &task.actor else { return Err(CoreError::AuthorizationDenied); };
                self.authorization.with_shared_device_effect_if_active(&shared, Some(&permission), member_id,
                    device_id, &key, key_qualified_at, || self.journal.accept_receiver_commit(
                        &proof.claims, &proof.claims.context, task.revision, now)).map_err(effect_error)?
            }
            HostedIo::Upload { .. } | HostedIo::UploadUnavailable | HostedIo::LocalFileMove(_)
            | HostedIo::LocalFileMoveUnavailable => return Err(CoreError::InvalidState),
        };
        let acceptance = accepted.receiver_acceptance.clone().ok_or(CoreError::EffectUncertain)?;
        drop(hosted);
        Ok(TransferManagementResponse::ReceiverCommitAccepted { acceptance, task: self.status(&accepted, current)? })
    }

    fn receiver_receipt(&self, context: &AuthenticatedTransferContext, proof: TransferSignedReceiverReceipt, now: u64)
        -> Result<TransferManagementResponse, CoreError> {
        let task = self.owned_task(&proof.claims.receipt.identity, context)?;
        if task.receipt.as_ref() == Some(&proof.claims.receipt) { return self.task_response(&task, context); }
        if task.receiver_acceptance.as_ref() != Some(&proof.claims.acceptance) { return Err(CoreError::Conflict); }
        let host = self.host()?;
        let (key, key_qualified_at) = host.session_store.shared_session_device_public_key_current(&self.source_id, &context.session_binding)
            .map_err(|_| CoreError::AuthorizationDenied)?;
        let public_key = super::decode_identity_public_key(&key).map_err(|_| CoreError::AuthorizationDenied)?;
        verify_transfer_receiver_receipt(&proof, &task.descriptor, &task.actor, &public_key).map_err(|_| CoreError::Integrity)?;
        let shared = SharedMemberContext::from_authenticated_session(self.source_id.clone(), context.session_binding.clone()).map_err(auth_error)?;
        let TransferActor::ServerMember { member_id, device_id } = &task.actor else { return Err(CoreError::AuthorizationDenied); };
        let updated = self.authorization.with_shared_device_effect_if_active(&shared, None, member_id, device_id, &key, key_qualified_at,
            || self.record_receipt(&task, &proof.claims.receipt, now)).map_err(effect_error)?;
        self.task_response(&updated, context)
    }
}

impl AuthorizationGuard for CurrentGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor, point: AuthorizationPoint) -> Result<(), CoreError> {
        let runtime = self.runtime.upgrade().ok_or(CoreError::SourceUnavailable)?;
        match self.qualification {
            SessionQualification::Refresh => runtime.domain_authorize(context, descriptor, &self.binding, point),
            SessionQualification::CurrentOnly => {
                if !matches!(&self.binding, DomainBinding::UserData(CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(_)))
                    || !matches!(point, AuthorizationPoint::RecoverReceipt | AuthorizationPoint::ReadSource) {
                    return Err(CoreError::AuthorizationDenied);
                }
                let (session, now) = runtime.qualify_current_only(context)?;
                runtime.domain_authorize_qualified(context, descriptor, &self.binding, point, &session, now)
            }
        }
    }
}

struct CurrentAppearanceFence {
    runtime: Weak<HostTransferRuntime>,
    binding: DomainBinding,
}
impl AppearanceCommitFence for CurrentAppearanceFence {
    fn with_commit(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        effect: &mut dyn FnMut() -> Result<TransferCommitReceipt, CoreError>) -> Result<TransferCommitReceipt, CoreError> {
        let runtime = self.runtime.upgrade().ok_or(CoreError::SourceUnavailable)?;
        runtime.domain_authorize(context, descriptor, &self.binding, AuthorizationPoint::Commit)?;
        let host = runtime.host()?;
        let (key, now) = host.session_store.shared_session_device_public_key_current(&runtime.source_id, &context.session_binding)
            .map_err(|_| CoreError::AuthorizationDenied)?;
        let shared = SharedMemberContext::from_authenticated_session(runtime.source_id.clone(), context.session_binding.clone()).map_err(auth_error)?;
        let TransferActor::ServerMember { member_id, device_id } = &context.actor else { return Err(CoreError::AuthorizationDenied); };
        // This is the existing appearance domain action, not a new delegable
        // A1 permission. The domain itself verifies the exact staged manifest.
        runtime.authorization.with_shared_device_effect_if_active(&shared, None, member_id, device_id, &key, now, effect)
            .map_err(effect_error)
    }
}

impl HostTransferRuntime {
    fn qualify_range(&self, grant: &AuthorizedBinaryTransfer, range: &BinaryRangeRequest) -> Result<(), CoreError> {
        let now = unix_ms();
        let current = self.journal.task_ticket_binding(&grant.ticket_binding, now)?;
        if current.context != grant.context || current.task.descriptor != grant.descriptor
            || current.task.descriptor.identity.transfer_id != range.transfer_id
            || current.task.descriptor.direction != range.direction
            || current.task.descriptor.chunk_length(range.offset).ok() != Some(range.length)
            || !matches!(current.task.progress.state, UnifiedTransferState::Admitted | UnifiedTransferState::Transferring) {
            return Err(CoreError::AuthorizationDenied);
        }
        let object = if range.direction == TransferDirection::Download { &grant.descriptor.source } else { &grant.descriptor.sink };
        if object != &range.object { return Err(CoreError::AuthorizationDenied); }
        let handle = self.handle(&grant.descriptor.identity)?;
        self.domain_authorize(&grant.context, &grant.descriptor, &handle.binding,
            if range.direction == TransferDirection::Download { AuthorizationPoint::ReadSource } else { AuthorizationPoint::WriteStaging })?;
        if range.direction == TransferDirection::Download && matches!(handle.binding, DomainBinding::File) {
            let hosted = handle.lock().map_err(|_| CoreError::StorageUnavailable)?;
            let HostedIo::FileDownload(download) = &hosted.io else { return Err(CoreError::Conflict); };
            let source = download.source.as_ref().ok_or(CoreError::SourceUnavailable)?;
            if source.describe()? != (SourceSnapshot { object: grant.descriptor.source.clone(), total_bytes: grant.descriptor.total_bytes }) { return Err(CoreError::Conflict); }
        }
        Ok(())
    }
}
impl BinaryTransferAuthority for HostTransferRuntime {
    fn begin_range(&self) -> Result<Option<Arc<dyn BinaryRangeActivity>>, BinaryDataError> {
        self.register_request_work().map(|activity| Some(Arc::new(activity) as Arc<dyn BinaryRangeActivity>)).map_err(binary_error)
    }
    fn begin_task_range(&self, request: &BinaryRangeRequest)
        -> Result<Option<Arc<dyn BinaryRangeActivity>>, BinaryDataError> {
        let app_work = self.register_request_work().map_err(binary_error)?;
        let handle = self.tasks.get(&request.transfer_id).map_err(binary_error)?;
        let task_work = handle.ranges.register().map_err(binary_error)?;
        Ok(Some(Arc::new((app_work, task_work))))
    }
    fn authorize(&self, ticket: &str, request: &BinaryRangeRequest) -> Result<AuthorizedBinaryTransfer, BinaryDataError> {
        let grant = self.journal.task_ticket(ticket, unix_ms()).map_err(binary_error)?;
        let authorized = AuthorizedBinaryTransfer { context: grant.context, descriptor: grant.task.descriptor,
            ticket_binding: grant.ticket_id, expires_at: UNIX_EPOCH + Duration::from_millis(grant.expires_at_unix_ms) };
        self.qualify_range(&authorized, request).map_err(binary_error)?;
        Ok(authorized)
    }
    fn reauthorize(&self, grant: &AuthorizedBinaryTransfer, request: &BinaryRangeRequest) -> Result<(), BinaryDataError> {
        // This is an existing callback's real qualification, not new admission.
        self.qualify_range(grant, request).map_err(binary_error)
    }
    fn transport_observer(&self, grant: &AuthorizedBinaryTransfer, _request: &BinaryRangeRequest)
        -> Result<Option<Arc<dyn BinaryRangeTransportObserver>>, BinaryDataError> {
        let handle = self.handle(&grant.descriptor.identity).map_err(binary_error)?;
        let stopped = Arc::clone(&self.app.state::<DesktopInterconnectState>().keepalive_stopped);
        let observer = activity::QualifiedRangeObserver::new(Arc::clone(&handle.ranges), grant, stopped)
            .map_err(binary_error)?;
        Ok(Some(Arc::new(observer)))
    }
}
impl BinaryTransferDomain for HostTransferRuntime {
    fn read_chunk(&self, grant: &AuthorizedBinaryTransfer, request: &BinaryRangeRequest) -> Result<Vec<u8>, BinaryDataError> {
        let handle = self.handle(&grant.descriptor.identity).map_err(binary_error)?;
        #[cfg(test)]
        {
            let gate = self.file_read_gate.lock().unwrap().clone();
            if let Some(gate) = gate && matches!(handle.binding, DomainBinding::File) {
                {
                    let hosted = handle.lock().map_err(|_| BinaryDataError::Unavailable)?;
                    if hosted.context != grant.context { return Err(BinaryDataError::Conflict); }
                    self.domain_authorize(&grant.context, &grant.descriptor, &handle.binding,
                        AuthorizationPoint::ReadSource).map_err(binary_error)?;
                }
                gate.pause_once(&grant.descriptor.identity.idempotency_key, Some(request.offset));
            }
        }
        let principal = match &grant.context.actor { TransferActor::ServerMember { member_id, .. } => member_id.clone(), _ => return Err(BinaryDataError::Unauthorized) };
        let _quantum = self.scheduler.acquire(ScheduledTransfer {
            transfer_id: yichen_transfer::integrity::sha256(format!("{}:{}{}", self.source_id.len(), self.source_id, request.transfer_id).as_bytes()),
            source_id: self.source_id.clone(), principal_id: principal, class: TrafficClass::Bulk,
            quantum_bytes: grant.descriptor.chunk_bytes,
        }, Instant::now() + Duration::from_secs(15), &AtomicBool::new(false)).map_err(binary_error)?;
        let mut hosted = handle.lock().map_err(|_| BinaryDataError::Unavailable)?;
        if hosted.context != grant.context { return Err(BinaryDataError::Conflict); }
        self.domain_authorize(&grant.context, &grant.descriptor, &handle.binding, AuthorizationPoint::ReadSource).map_err(binary_error)?;
        let bytes = match &mut hosted.io {
            HostedIo::FileDownload(download) => download.source.as_mut().ok_or(CoreError::SourceUnavailable)
                .and_then(|source| source.read_chunk(&request.object, request.offset, request.length)),
            HostedIo::AppearanceDownload(source) => source.as_mut().ok_or(CoreError::SourceUnavailable)
                .and_then(|source| source.read_chunk(&request.object, request.offset, request.length)),
            HostedIo::UserDataDownload(source) => source.as_mut().ok_or(CoreError::SourceUnavailable)
                .and_then(|source| source.read_chunk(&request.object, request.offset, request.length)),
            HostedIo::Upload { .. } | HostedIo::LocalFileMove(_) => Err(CoreError::InvalidState),
            HostedIo::UploadUnavailable | HostedIo::LocalFileMoveUnavailable => Err(CoreError::SourceUnavailable),
        }.map_err(binary_error);
        #[cfg(test)]
        if let Some(gate) = self.file_read_gate.lock().unwrap().clone() {
            gate.record_read(&grant.descriptor.identity.idempotency_key, request.offset,
                bytes.as_ref().map(Vec::len).map_err(|error| *error));
        }
        let bytes = bytes?;
        self.domain_authorize(&grant.context, &grant.descriptor, &handle.binding, AuthorizationPoint::ReadSource).map_err(binary_error)?;
        Ok(bytes)
    }
    fn stage_chunk(&self, grant: &AuthorizedBinaryTransfer, request: &BinaryRangeRequest, bytes: &[u8], digest: &str,
        authority: &dyn BinaryTransferAuthority) -> Result<(), BinaryDataError> {
        let handle = self.handle(&grant.descriptor.identity).map_err(binary_error)?;
        let mut hosted = handle.lock().map_err(|_| BinaryDataError::Unavailable)?;
        if hosted.restore_required || matches!(&hosted.io, HostedIo::UploadUnavailable) { return Err(BinaryDataError::Unavailable); }
        if hosted.context != grant.context || hosted.finish_running { return Err(BinaryDataError::Conflict); }
        authority.reauthorize(grant, request)?;
        let runtime = handle.binding.clone();
        // The native sink independently checks its destination authorization
        // and entity under its own bounded staging lock. Only source-authenticated
        // chunk digests enter the canonical evidence table.
        let guard = BorrowedCurrentGuard { runtime: self, binding: runtime };
        let HostedIo::Upload { session, sink } = &mut hosted.io else { return Err(BinaryDataError::Conflict); };
        session.receive_chunk(&grant.descriptor.source.version, request.offset, bytes, digest, unix_ms(),
            Instant::now() + Duration::from_secs(15), &AtomicBool::new(false), &guard, sink.as_mut()).map_err(binary_error)?;
        self.renew_live_upload_after_range(session, &grant.context, sink.as_ref(), &guard, unix_ms()).map_err(binary_error)?;
        authority.reauthorize(grant, request)?;
        handle.ranges.note_success(&grant.context).map_err(binary_error)?;
        Ok(())
    }
    fn observe_sent(&self, grant: &AuthorizedBinaryTransfer, request: &BinaryRangeRequest) -> Result<(), BinaryDataError> {
        self.qualify_range(grant, request).map_err(binary_error)?;
        let task = self.journal.canonical_task(&grant.descriptor.identity).map_err(binary_error)?.ok_or(BinaryDataError::Conflict)?;
        if task.descriptor != grant.descriptor || task.actor != grant.context.actor
            || task.descriptor.direction != TransferDirection::Download { return Err(BinaryDataError::Conflict); }
        // Capped transport volume includes retried ranges; it is deliberately
        // not a coverage proof and never changes receiver verification.
        let sent = task.sent_bytes.saturating_add(u64::from(request.length)).min(task.descriptor.total_bytes);
        let observed = if sent == task.sent_bytes { task } else {
            match self.journal.save_canonical_task(&task.descriptor.identity, &task.progress, task.revision, sent, None, None, unix_ms()) {
                Ok(task) => task,
                Err(CoreError::Conflict) => return Ok(()),
                Err(error) => return Err(binary_error(error)),
            }
        };
        // This clears only the observed network interruption. H2 accepting a
        // complete range is not receiver coverage, durable bytes or a receipt.
        let observed = match self.journal.record_canonical_range_success(&observed.descriptor.identity,
            &grant.context, observed.revision, unix_ms()) {
            Ok(task) => task, Err(CoreError::Conflict) => return Ok(()),
            Err(error) => return Err(binary_error(error)),
        };
        let handle = self.handle(&observed.descriptor.identity).map_err(binary_error)?;
        self.renew_download_resume_lease(&observed, &grant.context, &handle.binding, unix_ms()).map_err(binary_error)?;
        handle.ranges.note_success(&grant.context).map_err(binary_error)?;
        Ok(())
    }
}

struct BorrowedCurrentGuard<'a> { runtime: &'a HostTransferRuntime, binding: DomainBinding }
impl AuthorizationGuard for BorrowedCurrentGuard<'_> {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor, point: AuthorizationPoint) -> Result<(), CoreError> {
        self.runtime.domain_authorize(context, descriptor, &self.binding, point)
    }
}

struct DeclaredUploadSource(SourceSnapshot);
impl TransferSource for DeclaredUploadSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> { Ok(self.0.clone()) }
    fn read_chunk(&mut self, _: &TransferObjectRef, _: u64, _: u32) -> Result<Vec<u8>, CoreError> { Err(CoreError::SourceUnavailable) }
}

pub(crate) fn operation_digest(value: &impl serde::Serialize) -> Result<String, CoreError> { fingerprint(value) }

fn fingerprint(value: &impl serde::Serialize) -> Result<String, CoreError> {
    use sha2::Digest;
    Ok(super::hex(&sha2::Sha256::digest(serde_json::to_vec(value).map_err(|_| CoreError::InvalidContract)?)))
}
fn unix_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis().min(u128::from(u64::MAX)) as u64 }
fn terminal(state: UnifiedTransferState) -> bool {
    matches!(state, UnifiedTransferState::Completed | UnifiedTransferState::Cancelled | UnifiedTransferState::Revoked | UnifiedTransferState::Failed)
}
fn cancellable(task: &CanonicalTransferTask) -> bool {
    task.receiver_acceptance.is_none() && matches!(task.progress.state, UnifiedTransferState::Queued | UnifiedTransferState::Admitted
        | UnifiedTransferState::Transferring | UnifiedTransferState::Verifying | UnifiedTransferState::Paused | UnifiedTransferState::Disconnected)
}
fn file_error(error: FileError) -> CoreError {
    match error {
        FileError::InvalidRequest => CoreError::InvalidContract,
        FileError::Denied => CoreError::AuthorizationDenied,
        FileError::StaleReference | FileError::Conflict | FileError::BrowseLocationChanged => CoreError::Conflict,
        FileError::StorageIntegrity => CoreError::Integrity,
        FileError::StorageUnavailable => CoreError::StorageUnavailable,
        FileError::EffectUncertain | FileError::IntakeUncertain => CoreError::EffectUncertain,
        FileError::LimitExceeded => CoreError::LimitExceeded,
        FileError::NotFound | FileError::Unavailable | FileError::SourceUnsupported
        | FileError::SourceUnavailable => CoreError::SourceUnavailable,
    }
}
fn auth_error(error: ServerAuthorizationError) -> CoreError {
    match error {
        ServerAuthorizationError::Denied => CoreError::AuthorizationDenied,
        ServerAuthorizationError::Conflict | ServerAuthorizationError::IdempotencyConflict => CoreError::Conflict,
        ServerAuthorizationError::InvalidInput => CoreError::InvalidContract,
        ServerAuthorizationError::LimitExceeded => CoreError::LimitExceeded,
        _ => CoreError::StorageUnavailable,
    }
}
fn effect_error(error: ServerAuthorizedEffectError<CoreError>) -> CoreError {
    match error { ServerAuthorizedEffectError::Authorization(error) => auth_error(error), ServerAuthorizedEffectError::Effect(error) => error, ServerAuthorizedEffectError::EffectUncertain => CoreError::EffectUncertain }
}
fn binary_error(error: CoreError) -> BinaryDataError {
    match error {
        CoreError::AuthorizationDenied | CoreError::Expired => BinaryDataError::Unauthorized,
        CoreError::Revoked => BinaryDataError::Revoked,
        CoreError::Conflict | CoreError::InvalidState | CoreError::EffectUncertain => BinaryDataError::Conflict,
        CoreError::Integrity | CoreError::ReceiptMismatch => BinaryDataError::Integrity,
        CoreError::LimitExceeded => BinaryDataError::Limited,
        CoreError::InvalidContract | CoreError::UnsupportedVersion => BinaryDataError::InvalidRequest,
        _ => BinaryDataError::Unavailable,
    }
}

pub(crate) fn control_error(error: CoreError) -> &'static str {
    match error {
        CoreError::InvalidContract | CoreError::UnsupportedVersion => "transfer.invalid_request",
        CoreError::AuthorizationDenied => "transfer.denied",
        CoreError::Revoked => "transfer.revoked",
        CoreError::Expired => "transfer.expired",
        CoreError::InvalidState => "transfer.invalid_state",
        CoreError::Conflict => "transfer.conflict",
        CoreError::Integrity | CoreError::ReceiptMismatch => "transfer.integrity",
        CoreError::LimitExceeded => "transfer.limited",
        CoreError::EffectUncertain => "transfer.effect_uncertain",
        CoreError::SourceUnavailable => "transfer.source_unavailable",
        CoreError::StorageUnavailable => "transfer.storage_unavailable",
    }
}
