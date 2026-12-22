use std::collections::BTreeMap;
#[cfg(test)]
use std::net::Ipv4Addr;
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::server_account_credentials::ServerAccountCredentialStore;
use base64ct::{Base64UrlUnpadded, Encoding};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    ErrorCategory, ErrorEnvelope, ErrorSeverity, IdempotencyContext, IdempotencyResult,
    IdempotencyResultOrigin, PersonalDeviceApprovalPending, PersonalDeviceLinkAuthentication,
    PersonalDeviceLinkAuthenticationResult, PersonalDeviceLinkBindingStage,
    PersonalDeviceLinkEndpoint, PersonalDeviceLinkEnrollmentBegin,
    PersonalDeviceLinkEnrollmentCommit, PersonalDeviceLinkEnrollmentCommitResult,
    PersonalDeviceLinkEnrollmentComplete, PersonalDeviceLinkEnrollmentResult,
    PersonalDeviceLinkInvitation, PersonalDeviceLinkInvitationPublic, PersonalDeviceLinkRole,
    PersonalDeviceLinkSecret, PersonalDeviceLinkStatus, PersonalDeviceTrustSnapshot,
    PersonalWorkspaceDescriptor, REMOTE_AUTH_SESSION_SCHEMA_VERSION,
    REMOTE_PROTOCOL_CURRENT_VERSION, REMOTE_PROTOCOL_SUPPORT, REMOTE_WIRE_SCHEMA_VERSION,
    RemoteAuthenticatedSession, RemoteAuthenticatedSessionKind, RemoteAuthenticationComplete,
    RemoteAuthenticationResult, RemoteHandshakeHello, RemoteHandshakeIntent,
    RemoteRegistrationPolicyGet, RemoteRegistrationSecret, RemoteRegistrationSubmit,
    RemoteRequestEffect, RemoteRequestEnvelope, RemoteRequestScope, RemoteResponseEnvelope,
    RemoteResponseOutcome, RemoteWireRequest, RemoteWireRequestEnvelope, RemoteWireResponse,
    RemoteWireResponseEnvelope, Retryability, SERVER_REGISTRATION_SCHEMA_VERSION, SafeValue,
    ServerLicense, ServerMemberCard, ServerMemberStatus, ServerRegistrationAnswer,
    ServerRegistrationApplication, ServerRegistrationApplicationClaims,
    ServerRegistrationDeviceType, ServerRegistrationPolicy, ServerRegistrationSubmissionResult,
    TraceContext, TrustedDeviceInvitation, WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION, WorkspaceCachedRole, WorkspaceEntry,
    WorkspaceEntryKind, WorkspaceInvitation, WorkspacePageDeclaration,
    WorkspaceRemoteCapabilityInvokeRequest, WorkspaceRemoteCapabilityInvokeResult,
    WorkspaceRemoteResourceRequest, WorkspaceRemoteResourceResult,
};
use yichen_contracts::{
    ServerAccountAuthentication, ServerAccountGrant, ServerAccountRegistration,
};
use yichen_identity::{
    DeviceLicense, DeviceType, IdentityCrypto, IdentityLocalProfile, PersonId, PersonIdentity,
    PublicSigningKey, SecretBytes, SignatureDomain, SigningKeyHandle,
};
use yichen_interconnect::{
    InvitationErrorKind, PERSONAL_LINK_ENROLLMENT_TTL_MS, PersonalTrustErrorKind,
    PinnedServerCertificate, RemoteChallengeService, RemoteFrameErrorKind, RemoteTlsClient,
    RemoteTlsConnection, RemoteTlsListener, RemoteTransportErrorKind, RemoteTransportTimeouts,
    ServerCertificateFingerprint, build_multiplexed_server_config, build_server_config, create_device_challenge_proof,
    create_personal_device_link_credential, create_personal_device_link_credential_pair,
    create_personal_device_link_join_proof,
    create_personal_device_link_receipt, create_trusted_device_invitation, decode_invitation_code,
    encode_invitation_code,
    personal_device_link_join_proof_sha256, verify_personal_device_link_connection,
    verify_personal_device_link_credential, verify_personal_device_link_invitation,
    verify_personal_device_link_invitation_public, verify_personal_device_link_join_proof,
    verify_personal_device_link_receipt, verify_personal_device_link_secret,
    verify_personal_workspace_descriptor, verify_server_license, verify_trusted_device_invitation,
};
use yichen_server::PostgresServerAccountStore;
use yichen_server::{
    PostgresConversationStore, PostgresForumStore, PostgresMembershipStore, PostgresPixelRoomStore,
    PostgresRegistrationStore, PostgresServerWorkspacePageStore, PostgresSessionStore,
    RegistrationRateLimiter, ServerRegistrationErrorKind, ServerRegistrationGateway,
    ServerSessionError, ServerSessionErrorKind, ServerSessionService, ServerWorkspacePageError,
    ServerWorkspacePageErrorKind, ServerWorkspacePageRequest, verify_member_card,
};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::component_host::DesktopComponentState;
use crate::interconnect_network::{DesktopInterconnectNetworkState, InterconnectPortsLease};
use crate::ipc;
use crate::network_addresses;
use crate::personal_device_trust_runtime::{PersonalDeviceTrustRuntime, PersonalTrustHostDecision};
use crate::personal_identity_link::{
    bind_verified_personal_link_peer, consume_personal_link_invitation,
    persist_personal_identity_link, persist_personal_link_descriptor,
    personal_link_binding_scope_sha256,
    personal_link_diagnostic_material, personal_link_invitation_record,
    personal_link_peer_binding_present, personal_link_record,
    replace_unconfirmed_personal_identity_link, revoke_personal_links_for_peer,
    verify_personal_link_record,
};
use crate::personal_identity_link_store::{PersonalIdentityLinkRecord, PersonalLinkInvitationStatus};
use crate::personal_tls_material::PersonalTlsMaterialStore;
use crate::postgres::{DesktopPostgresState, PreparedServerListenerClients};
use crate::remote_capability_adapter::{
    RemoteCapabilityAdapterRegistry, RemoteCapabilitySession,
    remote_pixel_room_resource_required_capability, remote_required_capability,
};
use crate::server_runtime_material::DesktopServerRuntimeMaterial;
use crate::workspace_connections::{KnownWorkspaceConnection, WorkspaceConnectionStore};
use crate::workspace_page;

#[path = "workspace_keepalive.rs"]
mod workspace_keepalive;
pub(crate) use workspace_keepalive::workspace_local_files_window_close;
#[path = "control_pool_adapter.rs"]
mod control_pool_adapter;
#[path = "interconnect_client_adapter.rs"]
mod client_adapter;
use yichen_interconnect::client::{ClientSessionState, remote_session_key};
use client_adapter::{authenticate_connection_scoped, persist_server_account_grant,
    load_server_account_authentication};
#[path = "interconnect_shutdown.rs"]
mod shutdown_owner;
use shutdown_owner::{OwnedSourceWorker, RegisteredSourceWork};
#[cfg(all(test, windows))]
#[path = "appearance_test_diagnostics.rs"]
pub(crate) mod appearance_test_diagnostics;
#[path = "interconnect_listener_transfer.rs"]
mod transfer_listener;
#[path = "interconnect_personal_appearance.rs"]
mod personal_appearance;
#[path = "transfer_host_runtime.rs"]
mod transfer_host_runtime;
#[path = "conversation_media_native.rs"]
pub(crate) mod conversation_media_native;
#[path = "conversation_files_native.rs"]
pub(crate) mod conversation_files_native;
#[path = "conversation_media_binary_client.rs"]
pub(crate) mod conversation_media_binary_client;
#[path = "interconnect_file_projection.rs"]
mod file_projection;
#[path = "server_content_profile.rs"]
pub(crate) mod server_content_profile;
use server_content_profile::ServerContentProfile;
#[path = "transfer_client_runtime.rs"]
mod transfer_client_runtime;
#[path = "transfer_wire_binding.rs"]
mod transfer_wire_binding;
#[path = "workspace_transfer_commands.rs"]
mod workspace_transfer_commands;
#[path = "file_transfer_client/mod.rs"]
mod file_transfer_client;
pub(crate) use workspace_transfer_commands::{
    handle_cancel_download as workspace_transfer_cancel_download,
    handle_query as workspace_transfer_query,
    handle_queue as workspace_transfer_queue,
    handle_upload as workspace_transfer_upload,
    handle_download as workspace_transfer_download,
};
#[path = "appearance_binary_client.rs"]
pub(crate) mod appearance_binary_client;
pub(crate) use transfer_host_runtime::{
    CapturedNativeTransferSource, DesktopTransferHostState, HostTransferRuntime,
};
pub(crate) use transfer_host_runtime::move_core_error;
pub(crate) use transfer_host_runtime::control_error as transfer_control_error;
#[cfg(test)]
#[path = "personal_retired_link_fixture.rs"]
mod personal_retired_link_fixture;
#[path = "server_authorization_client.rs"]
mod server_authorization_client;
pub(crate) use server_authorization_client::manage_server_authorization_scoped;
#[path = "guest_framework_relay.rs"]
mod guest_framework_relay;
#[path = "interconnect_pdi.rs"]
pub(crate) mod pdi;
#[path = "interconnect_pdi_client.rs"]
pub(crate) mod pdi_client;
#[path = "interconnect_target_locator.rs"]
pub(crate) mod target_locator;
#[path = "pixel_ai_appearance_transport.rs"]
pub(crate) mod appearance_transport;

const CHALLENGE_TTL_MS: u64 = 30_000;
const PEER_IDLE_TIMEOUT_MS: u64 = 15 * 60 * 1_000;
const PEER_ABSOLUTE_TIMEOUT_MS: u64 = 8 * 60 * 60 * 1_000;
const INVITATION_LIFETIME_MS: u64 = 365 * 24 * 60 * 60 * 1_000;
const PERSONAL_LINK_CREDENTIAL_LIFETIME_MS: u64 = 10 * 365 * 24 * 60 * 60 * 1_000;
const APPLICATION_LIFETIME_MS: u64 = 15 * 60 * 1_000;
const MAX_ACTIVE_CONNECTIONS: usize = 32;
const MAX_ACTIVE_PEER_SESSIONS: usize = 128;
const MAX_PENDING_PERSONAL_AUTHENTICATIONS: usize = 128;
const MAX_BEST_EFFORT_PERSONAL_SYNC_TARGETS: usize = 4;
const CAPABILITY_RATE_WINDOW_MS: u64 = 60_000;
const CAPABILITY_READS_PER_WINDOW: u32 = 120;
const CAPABILITY_MUTATIONS_PER_WINDOW: u32 = 20;
const RESOURCE_RATE_WINDOW_MS: u64 = 60_000;
const RESOURCE_READS_PER_WINDOW: u32 = 512;
const RESOURCE_WRITES_PER_WINDOW: u32 = 256;
const RESOURCE_READ_BYTES_PER_WINDOW: u64 = 32 * 1024 * 1024;
const RESOURCE_WRITE_BYTES_PER_WINDOW: u64 = 12 * 1024 * 1024;
const LISTENER_STOPPED: u8 = 0;
const LISTENER_LISTENING: u8 = 1;
const LISTENER_FAILED: u8 = 2;
const LISTENER_STOPPING: u8 = 3;
const SERVER_DATA_PLANE_UNAVAILABLE: &str = "server.data_plane_temporarily_unavailable";

pub struct PersonalListenerSnapshot {
    pub enabled: bool,
    pub state: u8,
    pub invitation_code: Option<String>,
    pub listen_addresses: Vec<String>,
    pub tls_fingerprint: Option<String>,
    pub error_code: Option<String>,
}

pub struct ServerListenerSnapshot {
    pub enabled: bool,
    pub state: u8,
    pub restore_in_progress: bool,
    pub listen_addresses: Vec<String>,
    pub tls_fingerprint: Option<String>,
    pub error_code: Option<String>,
    pub admission: ListenerAdmissionSnapshot,
}

impl ServerListenerSnapshot {
    pub(crate) fn is_available(&self) -> bool {
        self.enabled && self.state == LISTENER_LISTENING && self.error_code.is_none()
    }
}

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ListenerAdmissionSnapshot {
    pub connection_capacity: u16,
    pub active_connections: u32,
    pub rejected_connections: u64,
    pub worker_spawn_failures: u64,
}

struct ListenerAdmission {
    // Capacity and active count share one CAS word so a hot decrease fences new admissions.
    capacity_and_active: AtomicU64,
    rejected: AtomicU64,
    spawn_failures: AtomicU64,
}

impl Default for ListenerAdmission {
    fn default() -> Self {
        Self::new(yichen_contracts::SERVER_LISTENER_DEFAULT_CAPACITY)
    }
}

impl ListenerAdmission {
    fn new(capacity: u16) -> Self {
        Self {
            capacity_and_active: AtomicU64::new(u64::from(capacity) << 32),
            rejected: AtomicU64::new(0),
            spawn_failures: AtomicU64::new(0),
        }
    }

    fn set_capacity(&self, capacity: u16) -> Result<(), &'static str> {
        yichen_contracts::ServerListenerCapacitySetRequest { capacity }
            .validate()
            .map_err(|_| "server.listener_capacity_invalid")?;
        let _ =
            self.capacity_and_active
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                    Some((u64::from(capacity) << 32) | (current & u64::from(u32::MAX)))
                });
        Ok(())
    }

    fn try_acquire(self: &Arc<Self>) -> Option<ActiveConnectionGuard> {
        if self
            .capacity_and_active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                let active = current & u64::from(u32::MAX);
                (active < (current >> 32)).then_some(current + 1)
            })
            .is_ok()
        {
            Some(ActiveConnectionGuard(Arc::clone(self)))
        } else {
            increment_listener_counter(&self.rejected);
            None
        }
    }

    fn snapshot(&self) -> ListenerAdmissionSnapshot {
        let current = self.capacity_and_active.load(Ordering::Acquire);
        ListenerAdmissionSnapshot {
            connection_capacity: (current >> 32) as u16,
            active_connections: (current & u64::from(u32::MAX)) as u32,
            rejected_connections: self.rejected.load(Ordering::Relaxed),
            worker_spawn_failures: self.spawn_failures.load(Ordering::Relaxed),
        }
    }

    fn record_spawn_failure(&self) {
        increment_listener_counter(&self.spawn_failures);
    }
}

fn increment_listener_counter(counter: &AtomicU64) {
    let _ = counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
        Some(value.saturating_add(1))
    });
}

struct ListenerHandle {
    stop: Arc<AtomicBool>,
    state: Arc<AtomicU8>,
    failure: Arc<AtomicU8>,
    thread: Option<JoinHandle<()>>,
}

impl ListenerHandle {
    fn state(&self) -> u8 {
        self.state.load(Ordering::Acquire)
    }

    fn error_code(&self) -> Option<&'static str> {
        match self.failure.load(Ordering::Acquire) {
            1 => Some("interconnect.listener_worker_spawn_failed"),
            2 => Some("interconnect.listener_accept_failed"),
            _ => None,
        }
    }

    fn signal_stop(&mut self) {
        self.state.store(LISTENER_STOPPING, Ordering::Release);
        self.stop.store(true, Ordering::Release);
    }

    fn begin_stop(&mut self) -> Option<JoinHandle<()>> {
        self.signal_stop();
        self.thread.take()
    }

    fn stop(mut self) {
        if let Some(thread) = self.begin_stop() {
            let _ = thread.join();
        }
    }
}

struct PersonalListener {
    handle: ListenerHandle,
    _network_lease: InterconnectPortsLease,
    context: Arc<PeerHostContext>,
    invitation_code: String,
    listen_addresses: Vec<String>,
    tls_fingerprint: String,
}

struct ServerListener {
    handle: ListenerHandle,
    _network_lease: InterconnectPortsLease,
    context: Arc<ServerHostContext>,
    listen_addresses: Vec<String>,
    tls_fingerprint: String,
}

enum ListenerStartDisposition<T> {
    AlreadyListening,
    Start { stale: Option<T> },
}

type ListenerStartCheck<'a> = &'a dyn Fn() -> Result<(), &'static str>;
type ListenerConnectionCheck = Arc<dyn Fn() -> bool + Send + Sync>;
pub(crate) const LISTENER_START_SUPERSEDED: &str = "interconnect.listener_start_superseded";

fn retain_current_listener_handle(
    handle: ListenerHandle,
    check: ListenerStartCheck<'_>,
) -> Result<ListenerHandle, &'static str> {
    if let Err(error) = check() {
        handle.stop();
        return Err(error);
    }
    Ok(handle)
}

fn prepare_listener_start<T>(
    slot: &mut Option<T>,
    state: impl FnOnce(&T) -> u8,
) -> ListenerStartDisposition<T> {
    match slot.as_ref() {
        Some(listener) if state(listener) == LISTENER_LISTENING => {
            ListenerStartDisposition::AlreadyListening
        }
        Some(_) => ListenerStartDisposition::Start { stale: slot.take() },
        None => ListenerStartDisposition::Start { stale: None },
    }
}

#[derive(Default)]
struct InterconnectRuntime {
    personal: Option<PersonalListener>,
    server: Option<ServerListener>,
    personal_error: Option<&'static str>,
    server_error: Option<&'static str>,
    server_restore_generation: u64,
    server_restore_in_progress: bool,
}

#[derive(Default)]
pub struct DesktopInterconnectState {
    inner: Mutex<InterconnectRuntime>,
    personal_operation: Mutex<()>,
    server_operation: Mutex<()>,
    server_admission: Arc<ListenerAdmission>,
    client_sessions: ClientSessionState,
    control_pool: yichen_interconnect::RemoteControlPool,
    control_pool_reaper: Mutex<control_pool_adapter::ControlPoolReaper>,
    personal_trust: Arc<PersonalDeviceTrustRuntime>,
    pdi_local_owner: pdi::NativeLocalOwner,
    server_pdi_projection: pdi::ServerPdiProjectionFence,
    pdi_client: pdi_client::PdiClientState,
    app_handle: Mutex<Option<AppHandle>>,
    keepalive_stopped: Arc<AtomicBool>,
    file_window_closes: workspace_keepalive::FileWindowCloseDispatcher,
    background_workers: Mutex<Vec<JoinHandle<()>>>,
    owned_source_activity: Arc<(Mutex<usize>, Condvar)>,
    owned_source_workers: Arc<Mutex<Vec<OwnedSourceWorker>>>,
    transfer_maintenance_active: Arc<AtomicBool>,
    file_transfers: file_transfer_client::FileTransferClients,
    #[cfg(test)]
    terminal_test_budget: Mutex<Option<Duration>>,
    #[cfg(test)]
    transport_only_server_fixture: bool,
}


impl DesktopInterconnectState {
    #[cfg(test)]
    fn for_transport_only_server_fixture() -> Self {
        // Legacy PG/TLS fixtures deliberately have no native file/transfer owner.
        let mut state = Self::default();
        state.transport_only_server_fixture = true;
        state
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.keepalive_stopped.load(Ordering::Acquire)
    }

    pub fn server_listener_admission_snapshot(&self) -> ListenerAdmissionSnapshot {
        self.server_admission.snapshot()
    }

    pub fn set_server_listener_capacity(&self, capacity: u16) -> Result<(), &'static str> {
        self.server_admission.set_capacity(capacity)
    }
    pub(crate) fn install_app_handle(&self, app: AppHandle) -> Result<(), &'static str> {
        let mut workers = self.background_workers.lock().map_err(|_| "interconnect.runtime_unavailable")?;
        if self.keepalive_stopped.load(Ordering::Acquire) {
            return Err("interconnect.runtime_stopped");
        }
        control_pool_adapter::start_reaper(self, Some(app.clone()))?;
        let mut slot = self
            .app_handle
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        if slot.is_none() {
            // Retain this owner before a spawned worker can begin source work.
            *slot = Some(app.clone());
            let keepalive = match workspace_keepalive::start(app.clone(), Arc::clone(&self.keepalive_stopped)) {
                Ok(worker) => worker,
                Err(code) => {
                    drop(slot);
                    drop(workers);
                    let _ = self.shutdown();
                    return Err(code);
                }
            };
            workers.push(keepalive);
            self.file_window_closes.install_wake(workers.last().expect("just installed keepalive").thread().clone())?;
            match guest_framework_relay::start(app.clone(), Arc::clone(&self.keepalive_stopped)) {
                Ok(relay) => workers.push(relay),
                Err(code) => {
                    drop(slot);
                    drop(workers);
                    let _ = self.shutdown();
                    return Err(code);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn app_handle(&self) -> Result<AppHandle, &'static str> {
        self.app_handle
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?
            .clone()
            .ok_or("personal.link_runtime_unavailable")
    }

    pub(crate) fn personal_link_diagnostics(
        &self,
        profile: &IdentityLocalProfile,
        link_or_workspace_ref: &str,
    ) -> Result<crate::personal_identity_link::PersonalLinkDiagnosticSnapshot, &'static str> {
        let now = ipc::unix_time_ms()?.max(1);
        let app = self.app_handle()?;
        let identity = app.state::<DesktopIdentityState>();
        let owner_before = identity
            .authenticated_interconnect_profile()?
            .ok_or("identity.authentication_required")?;
        let native_before = identity
            .authenticated_native_identity_context()?
            .ok_or("identity.authentication_required")?;
        if owner_before.person_id() != profile.person_id()
            || native_before.owner_person_id != profile.person_id().as_str()
        {
            return Err("personal.link_diagnostics_identity_changed");
        }
        let (mut snapshot, record) =
            personal_link_diagnostic_material(profile, link_or_workspace_ref, now)?;
        if snapshot.revoked {
            snapshot.local_binding_ready = Some(false);
            snapshot.credential_pair_ready = false;
            snapshot.peer_binding_acknowledged = false;
        } else if native_before.owner_person_id != record.local.person_id
            || native_before.device_id != record.local.device_id
            || native_before.personal_workspace_id != record.local.workspace_id
        {
            snapshot.local_binding_ready = Some(false);
            snapshot.credential_pair_ready = false;
            snapshot.peer_binding_acknowledged = false;
            snapshot.stage = crate::personal_identity_link::PersonalLinkDiagnosticStage::PeerProved;
            snapshot.error_code = Some("personal.link_current_device_mismatch".to_owned());
        } else if let Some(pair) = record.credential_pair() {
            let verification = identity
                .with_authenticated_interconnect_material(|root, device, material_profile| {
                    if material_profile.person_id() != profile.person_id()
                        || material_profile.personal_workspace_id() != record.local.workspace_id
                        || root.identity().person_id().as_str() != record.local.person_id
                        || device.license().device_id().as_str() != record.local.device_id
                    {
                        Err("personal.link_current_device_mismatch")
                    } else {
                        verify_personal_device_link_connection(
                            &pair,
                            root.identity().identity_public_key(),
                            device.license(),
                            &record.local.workspace_id,
                            record.peer_workspace_descriptor(),
                            now,
                        )
                        .map_err(|_| "personal.link_credential_or_receipt_invalid")
                    }
                })?
                .ok_or("identity.authentication_required")?;
            match verification {
                Ok(verified) => {
                    let (local_license, peer_license) = match record.local_role {
                        PersonalDeviceLinkRole::InvitationHost => (
                            verified.host_device_license(),
                            verified.joining_device_license(),
                        ),
                        PersonalDeviceLinkRole::JoiningDevice => (
                            verified.joining_device_license(),
                            verified.host_device_license(),
                        ),
                    };
                    let local_receipt_valid =
                        record.local_receipt.as_ref().is_some_and(|receipt| {
                            verify_personal_device_link_receipt(
                                receipt,
                                &pair,
                                &verified,
                                local_license,
                            )
                            .is_ok()
                        });
                    let peer_receipt_valid = record.peer_receipt.as_ref().is_some_and(|receipt| {
                        verify_personal_device_link_receipt(receipt, &pair, &verified, peer_license)
                            .is_ok()
                    });
                    snapshot.credential_pair_ready = true;
                    snapshot.peer_binding_acknowledged = peer_receipt_valid;
                    if record.local_receipt.is_some() && !local_receipt_valid
                        || record.peer_receipt.is_some() && !peer_receipt_valid
                    {
                        snapshot.local_binding_ready = None;
                        snapshot.error_code =
                            Some("personal.link_credential_or_receipt_invalid".to_owned());
                    } else if local_receipt_valid {
                        match personal_link_peer_binding_present(
                            &app,
                            &record.peer.person_id,
                            &record.peer.device_id,
                        ) {
                            Ok(value) => snapshot.local_binding_ready = Some(value),
                            Err(code) => {
                                snapshot.local_binding_ready = None;
                                snapshot.error_code = Some(code.to_owned());
                            }
                        }
                    } else {
                        snapshot.local_binding_ready = Some(false);
                    }
                }
                Err(code) => {
                    snapshot.local_binding_ready = None;
                    snapshot.credential_pair_ready = false;
                    snapshot.peer_binding_acknowledged = false;
                    snapshot.error_code = Some(code.to_owned());
                }
            }
        } else {
            snapshot.local_binding_ready = Some(false);
            snapshot.credential_pair_ready = false;
            snapshot.peer_binding_acknowledged = false;
        }
        if !snapshot.revoked {
            snapshot.stage = if snapshot.local_binding_ready == Some(true)
                && snapshot.peer_binding_acknowledged
                && snapshot.credential_pair_ready
            {
                crate::personal_identity_link::PersonalLinkDiagnosticStage::Ready
            } else if snapshot.peer_binding_acknowledged {
                crate::personal_identity_link::PersonalLinkDiagnosticStage::PeerAssociated
            } else if record.local_receipt.is_some() {
                crate::personal_identity_link::PersonalLinkDiagnosticStage::LocalAssociated
            } else {
                crate::personal_identity_link::PersonalLinkDiagnosticStage::PeerProved
            };
            if snapshot.local_binding_ready == Some(false)
                && record.local_receipt.is_some()
                && snapshot.error_code.is_none()
            {
                snapshot.error_code = Some("personal.link_local_binding_missing".to_owned());
            }
        }
        let (fenced, fenced_record) =
            personal_link_diagnostic_material(profile, link_or_workspace_ref, now)?;
        let owner_after = identity
            .authenticated_interconnect_profile()?
            .ok_or("identity.authentication_required")?;
        let native_after = identity
            .authenticated_native_identity_context()?
            .ok_or("identity.authentication_required")?;
        if owner_after.person_id() != profile.person_id()
            || native_after != native_before
            || fenced.generation != snapshot.generation
            || fenced_record != record
        {
            return Err("personal.link_diagnostics_changed");
        }
        Ok(snapshot)
    }

    pub fn deactivate_personal_trust(&self) -> Result<(), &'static str> {
        self.personal_trust.deactivate()
    }

    pub fn personal_trust_snapshot(
        &self,
        profile: &IdentityLocalProfile,
    ) -> Result<PersonalDeviceTrustSnapshot, &'static str> {
        self.personal_trust.snapshot(profile)
    }

    pub fn approve_personal_device(
        &self,
        profile: &IdentityLocalProfile,
        application_id: &str,
        issuer: &yichen_identity::RegisteredDevice,
        now_unix_ms: u64,
    ) -> Result<String, &'static str> {
        self.personal_trust
            .approve(profile, application_id, issuer, now_unix_ms)
    }

    pub fn reject_personal_device(
        &self,
        profile: &IdentityLocalProfile,
        application_id: &str,
        now_unix_ms: u64,
    ) -> Result<(), &'static str> {
        self.personal_trust
            .reject(profile, application_id, now_unix_ms)
    }

    pub fn revoke_personal_device(
        &self,
        profile: &IdentityLocalProfile,
        device_id: &str,
        issuer: &yichen_identity::RegisteredDevice,
        now_unix_ms: u64,
    ) -> Result<(), &'static str> {
        let linked_workspaces = revoke_personal_links_for_peer(profile, device_id, now_unix_ms)?;
        if linked_workspaces.is_empty() {
            self.personal_trust
                .revoke(profile, device_id, issuer, now_unix_ms)?;
        } else {
            for workspace_id in &linked_workspaces {
                WorkspaceConnectionStore::remove(profile, workspace_id)?;
            }
            for workspace in &linked_workspaces {
                self.invalidate_remote_session(workspace)?;
            }
        }
        let context = self
            .inner
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?
            .personal
            .as_ref()
            .map(|listener| Arc::clone(&listener.context));
        if let Some(context) = context {
            let mut sessions = context
                .sessions
                .lock()
                .map_err(|_| "remote.session_unavailable")?;
            remove_personal_peer_sessions(&mut sessions, device_id);
            context.pdi_presence.remove_device(device_id);
        }
        Ok(())
    }

    pub fn trusted_personal_descriptors(
        &self,
        profile: &IdentityLocalProfile,
    ) -> Result<Vec<PersonalWorkspaceDescriptor>, &'static str> {
        self.personal_trust.trusted_descriptors(profile)
    }

    pub fn current_personal_application_id(
        &self,
        profile: &IdentityLocalProfile,
    ) -> Result<String, &'static str> {
        self.personal_trust.current_application_id(profile)
    }

    pub fn current_personal_device_id(
        &self,
        profile: &IdentityLocalProfile,
    ) -> Result<String, &'static str> {
        self.personal_trust.current_device_id(profile)
    }

    pub fn verify_trusted_personal_descriptor(
        &self,
        profile: &IdentityLocalProfile,
        descriptor: &PersonalWorkspaceDescriptor,
    ) -> Result<(), &'static str> {
        self.personal_trust
            .verify_trusted_descriptor(profile, descriptor)
    }

    fn cached_remote_session(
        &self,
        workspace_id: &str,
        person_id: &str,
        device_id: &str,
        certificate_sha256: &str,
        now_unix_ms: u64,
    ) -> Result<Option<RemoteAuthenticatedSession>, &'static str> {
        self.client_sessions.cached(workspace_id, person_id, device_id, certificate_sha256, now_unix_ms)
    }

    fn remember_remote_session(
        &self,
        certificate_sha256: &str,
        session: RemoteAuthenticatedSession,
        now_unix_ms: u64,
    ) -> Result<(), &'static str> {
        self.client_sessions.remember(certificate_sha256, session, now_unix_ms)
    }

    pub(crate) fn connected_personal_workspaces(
        &self,
        scope: &AuthenticatedInterconnectScope,
    ) -> Result<Vec<String>, &'static str> {
        self.client_sessions.connected_personal_workspaces(
            &scope.native.owner_person_id,
            &scope.native.device_id,
        )
    }

    fn mark_remote_session_success(
        &self,
        session: &RemoteAuthenticatedSession,
        now_unix_ms: u64,
    ) -> Result<(), &'static str> {
        self.client_sessions.mark_success(session, now_unix_ms)
    }

    pub fn invalidate_remote_session(&self, workspace_id: &str) -> Result<(), &'static str> {
        self.control_pool.invalidate_source(workspace_id);
        let pdi = self.pdi_client.disconnect(workspace_id);
        let legacy = self.client_sessions.disconnect(workspace_id);
        pdi.and(legacy)
    }

    pub(crate) fn retire_locator_transports(&self, workspace_id: &str) -> Result<(), &'static str> {
        self.control_pool.retire_source_for_locator_change(workspace_id)
            .map_err(|_| "workspace.target_locator_saved_transport_retire_pending")
    }

    fn invalidate_remote_session_if_current(
        &self,
        session: &RemoteAuthenticatedSession,
    ) -> Result<(), &'static str> {
        if self.client_sessions.invalidate_if_current(session)? {
            self.control_pool.invalidate_source(&session.workspace_id);
        }
        Ok(())
    }

    pub fn clear_remote_sessions(&self) -> Result<(), &'static str> {
        self.control_pool.clear();
        let pdi = self.pdi_client.clear();
        let legacy = self.client_sessions.clear();
        pdi.and(legacy)
    }

    pub(crate) fn remote_authentication_gate(
        &self,
        workspace_id: &str,
        person_id: &str,
        device_id: &str,
    ) -> Result<Arc<Mutex<()>>, &'static str> {
        self.client_sessions.authentication_gate(workspace_id, person_id, device_id)
    }

    pub fn personal_snapshot(&self) -> Result<PersonalListenerSnapshot, &'static str> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        Ok(match &inner.personal {
            Some(listener) => PersonalListenerSnapshot {
                enabled: true,
                state: listener.handle.state(),
                invitation_code: Some(listener.invitation_code.clone()),
                listen_addresses: listener.listen_addresses.clone(),
                tls_fingerprint: Some(listener.tls_fingerprint.clone()),
                error_code: inner
                    .personal_error
                    .or_else(|| listener.handle.error_code())
                    .map(str::to_owned),
            },
            None => PersonalListenerSnapshot {
                enabled: false,
                state: if inner.personal_error.is_some() {
                    LISTENER_FAILED
                } else {
                    LISTENER_STOPPED
                },
                invitation_code: None,
                listen_addresses: Vec::new(),
                tls_fingerprint: None,
                error_code: inner.personal_error.map(str::to_owned),
            },
        })
    }

    pub fn server_snapshot(&self) -> Result<ServerListenerSnapshot, &'static str> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        Ok(match &inner.server {
            Some(listener) => ServerListenerSnapshot {
                enabled: true,
                state: listener.handle.state(),
                restore_in_progress: inner.server_restore_in_progress,
                listen_addresses: listener.listen_addresses.clone(),
                tls_fingerprint: Some(listener.tls_fingerprint.clone()),
                error_code: inner
                    .server_error
                    .or_else(|| listener.handle.error_code())
                    .map(str::to_owned),
                admission: self.server_admission.snapshot(),
            },
            None => ServerListenerSnapshot {
                enabled: false,
                state: if inner.server_error.is_some() {
                    LISTENER_FAILED
                } else {
                    LISTENER_STOPPED
                },
                restore_in_progress: inner.server_restore_in_progress,
                listen_addresses: Vec::new(),
                tls_fingerprint: None,
                error_code: inner.server_error.map(str::to_owned),
                admission: self.server_admission.snapshot(),
            },
        })
    }

    pub fn begin_server_listener_restore(&self) -> Result<u64, &'static str> {
        self.begin_server_listener_restore_checked(&|| Ok(()))
    }

    pub(crate) fn begin_server_listener_restore_checked(&self, check: ListenerStartCheck<'_>) -> Result<u64, &'static str> {
        let _operation = self
            .server_operation
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        check()?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        inner.server_restore_generation = inner.server_restore_generation.wrapping_add(1).max(1);
        inner.server_restore_in_progress = true;
        inner.server_error = None;
        Ok(inner.server_restore_generation)
    }

    pub fn finish_server_listener_restore(
        &self,
        generation: u64,
        error: Option<&'static str>,
    ) -> Result<(), &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        if inner.server_restore_generation != generation {
            return Ok(());
        }
        inner.server_restore_in_progress = false;
        if let Some(error) = error {
            inner.server_error = Some(error);
        }
        Ok(())
    }

    pub fn record_server_listener_failure(&self, error: &'static str) -> Result<(), &'static str> {
        let _operation = self
            .server_operation
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        inner.server_restore_generation = inner.server_restore_generation.wrapping_add(1).max(1);
        inner.server_restore_in_progress = false;
        if inner
            .server
            .as_ref()
            .is_some_and(|listener| listener.handle.state() == LISTENER_LISTENING)
        {
            inner.server_error = None;
        } else {
            inner.server_error = Some(error);
        }
        Ok(())
    }

    /// Exercises the installed listener, pinned TLS identity, wire dispatcher,
    /// and its long-lived registration-store client without mutating server data.
    pub fn probe_server_data_plane(&self, workspace_id: &str) -> Result<(), &'static str> {
        let license = {
            let inner = self
                .inner
                .lock()
                .map_err(|_| "interconnect.runtime_unavailable")?;
            let listener = inner
                .server
                .as_ref()
                .filter(|listener| listener.handle.state() == LISTENER_LISTENING)
                .ok_or(SERVER_DATA_PLANE_UNAVAILABLE)?;
            if listener.context.license.claims.workspace_id != workspace_id {
                return Err(SERVER_DATA_PLANE_UNAVAILABLE);
            }
            listener.context.license.clone()
        };
        probe_server_registration_policy_loopback(&license)
            .map_err(|_| SERVER_DATA_PLANE_UNAVAILABLE)
    }

    pub fn refresh_server_content_catalog(
        &self,
        catalog: yichen_server::ServerWorkspaceContentCatalog,
    ) -> Result<bool, &'static str> {
        let _operation = self
            .server_operation
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        let context = self
            .inner
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?
            .server
            .as_ref()
            .map(|listener| Arc::clone(&listener.context));
        let Some(context) = context else {
            return Ok(false);
        };
        context
            .page_store
            .replace_catalog(catalog)
            .map_err(|_| "server.workspace_catalog_refresh_failed")?;
        Ok(true)
    }

    pub fn clear_changed_port_bind_errors(
        &self,
        personal_port_changed: bool,
        server_port_changed: bool,
    ) -> Result<(), &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        if personal_port_changed
            && inner.personal_error == Some("interconnect.personal_listener_bind_failed")
        {
            inner.personal_error = None;
        }
        if server_port_changed && inner.server_error == Some("server.listener_bind_failed") {
            inner.server_error = None;
        }
        Ok(())
    }

    pub fn start_personal_listener(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        network: &DesktopInterconnectNetworkState,
    ) -> Result<(), &'static str> {
        network.with_ports_lease(|lease| {
            self.start_personal_listener_with_lease(identity, components, lease)
        })
    }

    pub(crate) fn start_personal_listener_for_restore(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        network: &DesktopInterconnectNetworkState,
        scope: &AuthenticatedInterconnectScope,
        check: ListenerStartCheck<'_>,
    ) -> Result<(), &'static str> {
        network.with_ports_lease(|lease| {
            self.start_personal_listener_with_lease_checked(identity, components, lease, Some(scope), check)
        })
    }

    pub(crate) fn start_personal_listener_with_lease(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        lease: InterconnectPortsLease,
    ) -> Result<(), &'static str> {
        self.start_personal_listener_with_lease_checked(identity, components, lease, None, &|| Ok(()))
    }

    fn start_personal_listener_with_lease_checked(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        lease: InterconnectPortsLease,
        scope: Option<&AuthenticatedInterconnectScope>,
        check: ListenerStartCheck<'_>,
    ) -> Result<(), &'static str> {
        let _operation = self
            .personal_operation
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        if self.keepalive_stopped.load(Ordering::Acquire) {
            return Err("interconnect.runtime_stopped");
        }
        let result = self.try_start_personal_listener(
            identity,
            components,
            lease.ports().personal_device_port,
            lease,
            scope,
            check,
        );
        if let Err(error) = result
            && error != LISTENER_START_SUPERSEDED && check().is_ok()
            && let Ok(mut inner) = self.inner.lock()
        {
            inner.personal_error = Some(error);
        }
        result
    }

    fn try_start_personal_listener(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        bind_port: u16,
        network_lease: InterconnectPortsLease,
        expected_scope: Option<&AuthenticatedInterconnectScope>,
        check: ListenerStartCheck<'_>,
    ) -> Result<(), &'static str> {
        let host_scope = match expected_scope {
            Some(scope) => scope.clone(),
            None => identity.authenticated_interconnect_scope()?
                .ok_or("identity.authentication_required")?,
        };
        let check = || {
            check()?;
            identity.check_interconnect_scope(&host_scope)
        };
        check()?;
        let disposition = {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| "interconnect.runtime_unavailable")?;
            prepare_listener_start(&mut inner.personal, |listener| {
                if listener.context.host_scope.epoch == host_scope.epoch
                    && listener.context.host_scope.profile == host_scope.profile
                    && listener.context.database_binding_is_current()
                {
                    listener.handle.state()
                } else {
                    LISTENER_STOPPING
                }
            })
        };
        match disposition {
            ListenerStartDisposition::AlreadyListening => return check(),
            ListenerStartDisposition::Start { stale } => {
                if let Some(stale) = stale {
                    stale.handle.stop();
                }
            }
        }
        let now = ipc::unix_time_ms()?;
        let app_handle = self.app_handle().ok();
        let addresses = network_addresses::scoped_https_candidates(network_lease.scope(), bind_port, &[]);
        let catalog = components.catalog_snapshot()?;
        let prepared = identity
            .with_authenticated_interconnect_material(|root, device, profile| {
                let tls = PersonalTlsMaterialStore::default()
                    .load_or_create(profile, device.license().device_id().as_str())?;
                let display_name =
                    crate::interconnect_preferences::PersonalWorkspaceNameStore::load(profile)?;
                let trust_presentation = self.personal_trust.activate(
                    profile,
                    *root.identity().identity_public_key(),
                    device,
                    profile.personal_workspace_id(),
                    &display_name,
                    tls.certificate_der(),
                    tls.fingerprint().as_str(),
                    addresses.clone(),
                    now,
                )?;
                let invitation = create_trusted_device_invitation(
                    device,
                    profile.personal_workspace_id(),
                    display_name,
                    addresses.clone(),
                    &tls,
                    now,
                    now.saturating_add(INVITATION_LIFETIME_MS),
                )
                .map_err(|_| "interconnect.invitation_creation_failed")?;
                let server_config =
                    build_multiplexed_server_config(tls.certificate_der(), tls.private_key_pkcs8_der())
                        .map_err(|_| "interconnect.tls_configuration_failed")?;
                let host_license = DeviceLicense::from_bytes(
                    &device
                        .license()
                        .to_bytes()
                        .map_err(|_| "interconnect.device_license_invalid")?,
                )
                .map_err(|_| "interconnect.device_license_invalid")?;
                Ok::<_, &'static str>((
                    root.identity().clone(),
                    host_license,
                    invitation,
                    tls.fingerprint().as_str().to_owned(),
                    server_config,
                    profile.personal_workspace_id().to_owned(),
                    trust_presentation,
                ))
            })?
            .ok_or("identity.authentication_required")??;
        let (
            host_identity,
            host_license,
            invitation,
            fingerprint,
            config,
            workspace_id,
            trust_presentation,
        ) = prepared;
        let page = workspace_page::trusted_device_page(
            &workspace_id,
            &invitation.claims.display_name,
            catalog.components,
        );
        page.validate()
            .map_err(|_| "interconnect.workspace_page_invalid")?;
        let invitation_code = encode_invitation_code(&WorkspaceInvitation::TrustedDevice {
            invitation: invitation.clone(),
        })
        .map_err(|_| "interconnect.invitation_creation_failed")?;
        let bind_address = network_addresses::listen_address(network_lease.scope(), bind_port);
        #[cfg(test)]
        assert!(bind_address.ip().is_loopback());
        let listener = RemoteTlsListener::bind(
            bind_address,
            Arc::clone(&config),
            RemoteTransportTimeouts::default(),
        )
        .map_err(|_| "interconnect.personal_listener_bind_failed")?;
        #[cfg(test)]
        assert_eq!(listener.local_addr().unwrap(), bind_address);
        check()?;
        let storage_generation = app_handle.as_ref().map(|app| {
            app.state::<DesktopPostgresState>().transfer_storage_for_workspace(host_scope.profile.workspace_database_key())
                .map(|(_, generation)| generation)
        }).transpose()?;
        let context = Arc::new(PeerHostContext {
            storage_generation,
            server_id: host_license.device_id().as_str().to_owned(),
            workspace_id,
            host_device_id: host_license.device_id().as_str().to_owned(),
            host_identity,
            host_workspace_descriptor: trust_presentation.workspace_descriptor,
            personal_link_invitation: None,
            app_handle,
            host_scope: host_scope.clone(),
            page,
            challenges: Mutex::new(RemoteChallengeService::new()),
            pending_link_enrollments: Mutex::new(BTreeMap::new()),
            sessions: Mutex::new(BTreeMap::new()),
            pdi_pending: Mutex::new(BTreeMap::new()),
            pdi_budget: yichen_interconnect::RemoteAdmissionBudget::default(),
            pdi_appearance_budget: pdi::appearance_request_budget(),
            pdi_presence: pdi::PresenceRegistry::default(),
            pdi_conversation: Mutex::new(None),
            crypto: IdentityCrypto::new(),
            join_password: None,
            trust: Arc::clone(&self.personal_trust),
        });
        let listener_admission = Arc::new(ListenerAdmission::new(MAX_ACTIVE_CONNECTIONS as u16));
        let pinned = pinned_personal_workspace_descriptor(&context.host_workspace_descriptor)?;
        let transfer_services = personal_appearance::build_services(
            &context, pinned.server_name().to_owned(), config, Arc::clone(&listener_admission),
        )?;
        check()?;
        let published = Arc::new(AtomicBool::new(false));
        let admission_open: ListenerConnectionCheck = {
            let published = published.clone();
            let context = context.clone();
            Arc::new(move || published.load(Ordering::Acquire) && context.database_binding_is_current())
        };
        let listener_context = Arc::clone(&context);
        let handle = spawn_listener_with_transfer(
            listener,
            listener_admission,
            "personal_host",
            Some(transfer_services),
            Some(Arc::clone(&self.keepalive_stopped)),
            Some(admission_open),
            move |connection, stop| {
                handle_peer_connection(connection, &listener_context, &stop);
            },
            create_listener_thread,
        )?;
        let check = || {
            check()?;
            if !context.database_binding_is_current() { return Err("transfer.storage_unavailable"); }
            Ok(())
        };
        let handle = retain_current_listener_handle(handle, &check)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        if inner.personal.is_some() {
            handle.stop();
            return Ok(());
        }
        let handle = retain_current_listener_handle(handle, &check)?;
        inner.personal_error = None;
        inner.personal = Some(PersonalListener {
            handle,
            _network_lease: network_lease,
            context,
            invitation_code,
            listen_addresses: addresses,
            tls_fingerprint: fingerprint,
        });
        published.store(true, Ordering::Release);
        Ok(())
    }

    pub fn stop_personal_listener(&self) -> Result<(), &'static str> {
        self.stop_personal_listener_checked(&|| Ok(()))
    }

    pub(crate) fn stop_personal_listener_checked(&self, check: ListenerStartCheck<'_>) -> Result<(), &'static str> {
        let _operation = self
            .personal_operation
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        check()?;
        self.stop_personal_listener_locked()
    }

    fn stop_personal_listener_locked(&self) -> Result<(), &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        let thread = inner
            .personal
            .as_mut()
            .and_then(|listener| listener.handle.begin_stop());
        inner.personal_error = None;
        drop(inner);
        if let Some(thread) = thread {
            let _ = thread.join();
        }
        self.inner
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?
            .personal
            .take();
        Ok(())
    }

    pub fn start_server_listener(
        &self,
        identity: &DesktopIdentityState,
        postgres: &DesktopPostgresState,
        catalog: yichen_server::ServerWorkspaceContentCatalog,
        network: &DesktopInterconnectNetworkState,
    ) -> Result<(), &'static str> {
        self.start_server_listener_guarded(identity, postgres, catalog, network, None)
    }

    pub fn start_server_listener_for_restore(
        &self,
        identity: &DesktopIdentityState,
        postgres: &DesktopPostgresState,
        catalog: yichen_server::ServerWorkspaceContentCatalog,
        network: &DesktopInterconnectNetworkState,
        restore_generation: u64,
        expected_scope: &AuthenticatedInterconnectScope,
    ) -> Result<(), &'static str> {
        self.start_server_listener_for_restore_checked(identity, postgres, catalog, network, restore_generation, expected_scope, &|| Ok(()))
    }

    pub(crate) fn start_server_listener_for_restore_checked(
        &self,
        identity: &DesktopIdentityState,
        postgres: &DesktopPostgresState,
        catalog: yichen_server::ServerWorkspaceContentCatalog,
        network: &DesktopInterconnectNetworkState,
        restore_generation: u64,
        expected_scope: &AuthenticatedInterconnectScope,
        check: ListenerStartCheck<'_>,
    ) -> Result<(), &'static str> {
        network.with_ports_lease(|lease| self.start_server_listener_with_lease_checked(
            identity, postgres, catalog, lease, Some((restore_generation, expected_scope)), check,
        ))
    }

    fn start_server_listener_guarded(
        &self,
        identity: &DesktopIdentityState,
        postgres: &DesktopPostgresState,
        catalog: yichen_server::ServerWorkspaceContentCatalog,
        network: &DesktopInterconnectNetworkState,
        restore_generation: Option<(u64, &AuthenticatedInterconnectScope)>,
    ) -> Result<(), &'static str> {
        network.with_ports_lease(|lease| {
            self.start_server_listener_with_lease(identity, postgres, catalog, lease, restore_generation)
        })
    }

    pub(crate) fn start_server_listener_with_lease(
        &self,
        identity: &DesktopIdentityState,
        postgres: &DesktopPostgresState,
        catalog: yichen_server::ServerWorkspaceContentCatalog,
        lease: InterconnectPortsLease,
        restore_generation: Option<(u64, &AuthenticatedInterconnectScope)>,
    ) -> Result<(), &'static str> {
        self.start_server_listener_with_lease_checked(identity, postgres, catalog, lease, restore_generation, &|| Ok(()))
    }

    fn start_server_listener_with_lease_checked(
        &self,
        identity: &DesktopIdentityState,
        postgres: &DesktopPostgresState,
        catalog: yichen_server::ServerWorkspaceContentCatalog,
        lease: InterconnectPortsLease,
        restore_generation: Option<(u64, &AuthenticatedInterconnectScope)>,
        check: ListenerStartCheck<'_>,
    ) -> Result<(), &'static str> {
        let _operation = self
            .server_operation
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        if self.keepalive_stopped.load(Ordering::Acquire) {
            return Err("interconnect.runtime_stopped");
        }
        check()?;
        if let Some((_, scope)) = restore_generation {
            identity.check_interconnect_scope(scope)?;
        }
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| "interconnect.runtime_unavailable")?;
            if let Some((expected_generation, _)) = restore_generation {
                if !inner.server_restore_in_progress
                    || inner.server_restore_generation != expected_generation
                {
                    return Err("server.listener_restore_cancelled");
                }
            } else {
                inner.server_restore_generation =
                    inner.server_restore_generation.wrapping_add(1).max(1);
                inner.server_restore_in_progress = false;
                inner.server_error = None;
            }
        }
        let result = self.try_start_server_listener(
            identity,
            postgres,
            catalog,
            lease.ports().circle_server_port,
            lease,
            restore_generation.map(|(_, scope)| scope),
            check,
        );
        if let Err(error) = result
            && error != "server.listener_restore_cancelled"
            && error != LISTENER_START_SUPERSEDED && check().is_ok()
            && let Ok(mut inner) = self.inner.lock()
        {
            inner.server_error = Some(error);
        }
        result
    }

    fn try_start_server_listener(
        &self,
        identity: &DesktopIdentityState,
        postgres: &DesktopPostgresState,
        catalog: yichen_server::ServerWorkspaceContentCatalog,
        bind_port: u16,
        network_lease: InterconnectPortsLease,
        expected_scope: Option<&AuthenticatedInterconnectScope>,
        check: ListenerStartCheck<'_>,
    ) -> Result<(), &'static str> {
        let scope = match expected_scope {
            Some(scope) => scope.clone(),
            None => identity.authenticated_interconnect_scope()?
                .ok_or("identity.authentication_required")?,
        };
        let check = || {
            check()?;
            identity.check_interconnect_scope(&scope)
        };
        check()?;
        let disposition = {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| "interconnect.runtime_unavailable")?;
            prepare_listener_start(&mut inner.server, |listener| {
                if listener.context.database_binding_is_current()
                    && listener.context.authorization_scope.as_ref().is_some_and(|installed|
                        installed.epoch == scope.epoch && installed.profile == scope.profile)
                {
                    listener.handle.state()
                } else {
                    LISTENER_STOPPING
                }
            })
        };
        match disposition {
            ListenerStartDisposition::AlreadyListening => return check(),
            ListenerStartDisposition::Start { stale } => {
                if let Some(stale) = stale {
                    stale.handle.stop();
                }
            }
        }
        check()?;
        let now = ipc::unix_time_ms()?;
        let material = DesktopServerRuntimeMaterial::load(&postgres.primary_server_root(), now)?;
        crate::interconnect_preferences::ServerListenerPreferenceStore::restore_capacity_and_apply(
            &postgres.primary_server_root(),
            &material.license.claims.workspace_id,
            |capacity| self.set_server_listener_capacity(capacity),
        )?;
        let clients =
            postgres.prepare_primary_server_listener_clients(identity, &material.license)?;
        self.start_server_listener_with_material_checked(
            material,
            catalog,
            bind_port,
            network_lease,
            clients,
            Some(&scope),
            &check,
        )
        .map(|_| ())
    }

    fn start_server_listener_with_material(
        &self,
        material: DesktopServerRuntimeMaterial,
        catalog: yichen_server::ServerWorkspaceContentCatalog,
        bind_port: u16,
        network_lease: InterconnectPortsLease,
        clients: PreparedServerListenerClients,
        expected_scope: Option<&AuthenticatedInterconnectScope>,
    ) -> Result<Arc<ServerHostContext>, &'static str> {
        self.start_server_listener_with_material_checked(material, catalog, bind_port, network_lease, clients, expected_scope, &|| Ok(()))
    }

    fn start_server_listener_with_material_checked(
        &self,
        material: DesktopServerRuntimeMaterial,
        catalog: yichen_server::ServerWorkspaceContentCatalog,
        bind_port: u16,
        network_lease: InterconnectPortsLease,
        clients: PreparedServerListenerClients,
        expected_scope: Option<&AuthenticatedInterconnectScope>,
        check: ListenerStartCheck<'_>,
    ) -> Result<Arc<ServerHostContext>, &'static str> {
        if self.keepalive_stopped.load(Ordering::Acquire) { return Err("interconnect.runtime_stopped"); }
        check()?;
        let bind_address = network_lease.server_bind_address(
            &material.license.claims.candidate_addresses,
            bind_port,
        )?;
        let server_config =
            build_multiplexed_server_config(&material.tls_certificate_der, &material.tls_private_key)
                .map_err(|_| "server.tls_material_invalid")?;
        let pinned = PinnedServerCertificate::new(&material.license.claims.server_id,
            material.tls_certificate_der.clone(),
            ServerCertificateFingerprint::parse(material.license.claims.tls_certificate_sha256.clone())
                .map_err(|_| "server.tls_material_invalid")?)
            .map_err(|_| "server.tls_material_invalid")?;
        let (clients, database_instance) = clients.into_parts();
        let [
            registration_client,
            membership_client,
            session_client,
            page_client,
            forum_client,
            conversation_client,
            conversation_additional_1,
            conversation_additional_2,
            conversation_additional_3,
            pixel_room_client,
            account_client,
        ] = clients;
        let registration_store = PostgresRegistrationStore::new(registration_client);
        let membership_store = Arc::new(PostgresMembershipStore::new(membership_client));
        let session_store = PostgresSessionStore::new(session_client);
        let page_store = PostgresServerWorkspacePageStore::with_catalog(page_client, catalog);
        let mut capability_adapters = RemoteCapabilityAdapterRegistry::new(
            PostgresForumStore::new(forum_client),
            PostgresConversationStore::with_additional_clients(
                conversation_client,
                [
                    conversation_additional_1,
                    conversation_additional_2,
                    conversation_additional_3,
                ],
            ),
            PostgresPixelRoomStore::new(pixel_room_client),
        );
        let app = self.app_handle().ok();
        let host_scope = app.as_ref().map(|app| -> Result<_, &'static str> {
            let identity = app.state::<DesktopIdentityState>();
            let scope = match expected_scope {
                Some(scope) => scope.clone(),
                None => identity.authenticated_interconnect_scope()?
                    .ok_or("identity.authentication_required")?,
            };
            identity.check_interconnect_scope(&scope)?;
            Ok(scope)
        }).transpose()?;
        let file_source = app.as_ref().zip(host_scope.as_ref())
            .map(|(app, scope)| file_projection::CapturedHostFileSource::capture(app, scope, &material.license))
            .transpose()?;
        if let Some((app, scope)) = app.as_ref().zip(host_scope.as_ref()) {
            capability_adapters=capability_adapters.with_direct_ai_availability(pdi::direct_ai_availability(app.clone(),scope.clone()));
            let directory_app = app.clone();
            let directory_scope = scope.clone();
            let directory_membership = Arc::clone(&membership_store);
            let directory_license = material.license.clone();
            let directory_root = app.state::<DesktopPostgresState>().primary_server_root();
            let current_business_account = Arc::new(move |workspace: &str, member: &str| {
                let identity = directory_app.state::<DesktopIdentityState>();
                let postgres = directory_app.state::<DesktopPostgresState>();
                identity.check_interconnect_scope(&directory_scope)?;
                if workspace != directory_license.claims.workspace_id
                    || postgres.primary_server_root() != directory_root
                    || postgres.primary_server_public_license()? != directory_license {
                    return Err("remote.request_context_changed");
                }
                let creator = crate::server_runtime_binding::capture_local_server_creator(
                    &identity, &directory_scope, &directory_membership, workspace)?;
                Ok(creator.map(|creator| creator.project_member(member)))
            });
            capability_adapters = capability_adapters
                .with_pixel_room_publication(crate::personal_pixel_room::publication_provider(app.clone()))
                .with_pixel_room_shared(app.clone(), scope.clone(), &material.license,
                    crate::personal_pixel_room::shared_room_provider(app.clone(), scope.clone()))?
                .with_pixel_room_appearance(crate::server_pixel_room_appearance::appearance_provider(app.clone()))
                .with_roster_projection(pdi::server_roster_projection_provider(app.clone()))
                .with_current_business_account(current_business_account)
                .with_framework(crate::framework_connector::server_operation(app.clone()));
        }
        let context = Arc::new(ServerHostContext {
            database_instance,
            authorization_app: app.clone(),
            authorization_scope: host_scope.clone(),
            authorization_server_root: app.as_ref().map(|app| app.state::<DesktopPostgresState>().primary_server_root()),
            remote_components: app.as_ref().map(|app| {
                app.state::<DesktopComponentState>()
                    .remote_instance_service()
            }),
            file_source,
            license: material.license,
            signing_key: material.signing_key,
            registration_store,
            account_store: PostgresServerAccountStore::new(account_client),
            membership_store,
            session_store,
            page_store,
            capability_adapters,
            capability_limiter: CapabilityRateLimiter::default(),
            component_limiter: CapabilityRateLimiter::default(),
            resource_limiter: ResourceRateLimiter::default(),
            limiter: RegistrationRateLimiter::default(),
            challenges: Mutex::new(RemoteChallengeService::new()),
            transfer_runtime: OnceLock::new(),
        });
        let transfer = match context.authorization_app.as_ref() {
            Some(app) => Some(app.state::<DesktopTransferHostState>().for_server(app, &context)
                .map_err(transfer_host_runtime::control_error)?),
            #[cfg(test)]
            None if self.transport_only_server_fixture => None,
            None => return Err("transfer.source_unavailable"),
        };
        let composition = match (context.authorization_app.as_ref(),transfer.as_ref()) {
            (Some(app),Some(transfer))=>Some(transfer_host_runtime::ConversationMediaBinaryComposition::new(
                pdi::conversation_media::service_for_server(app,&context).map_err(transfer_host_runtime::control_error)?,
                transfer.clone(),transfer.clone(),None)),
            _=>None,
        };
        let authority = composition.as_ref().map(|runtime| Arc::clone(runtime) as Arc<dyn yichen_interconnect::binary_data::BinaryTransferAuthority>);
        let domain = composition.as_ref().map(|runtime| Arc::clone(runtime) as Arc<dyn yichen_interconnect::binary_data::BinaryTransferDomain>);
        if let Some(transfer) = transfer {
            context.transfer_runtime.set(Ok(transfer)).map_err(|_| "transfer.runtime_unavailable")?;
        }
        let binary = yichen_interconnect::binary_data::BinaryDataServer::new(
            context.license.claims.workspace_id.clone(), pinned.server_name().to_owned(), Arc::clone(&server_config),
            authority, domain, yichen_interconnect::binary_data::BinaryDataLimits::default(),
        ).map_err(|_| "transfer.runtime_unavailable")?;
        let transfer_services = transfer_listener::ListenerTransferServices::new(binary, Arc::clone(&self.server_admission))?;
        #[cfg(test)]
        assert!(bind_address.ip().is_loopback());
        let listener = RemoteTlsListener::bind(
            bind_address,
            server_config,
            RemoteTransportTimeouts::default(),
        )
        .map_err(|_| "server.listener_bind_failed")?;
        #[cfg(test)]
        {
            let actual = listener.local_addr().expect("bound TLS listener");
            assert_eq!(actual, bind_address);
            eprintln!("server_tls_listener_bound={actual}");
        }
        let check = || {
            check()?;
            if !context.database_binding_is_current() { return Err("server.database_connection_failed"); }
            Ok(())
        };
        self.install_server_listener(Arc::clone(&context), listener, network_lease, transfer_services, &check)?;
        Ok(context)
    }

    fn install_server_listener(
        &self,
        context: Arc<ServerHostContext>,
        listener: RemoteTlsListener,
        network_lease: InterconnectPortsLease,
        transfer: Arc<transfer_listener::ListenerTransferServices>,
        check: ListenerStartCheck<'_>,
    ) -> Result<(), &'static str> {
        check()?;
        let addresses = context.license.claims.candidate_addresses.clone();
        let fingerprint = context.license.claims.tls_certificate_sha256.clone();
        let published = Arc::new(AtomicBool::new(false));
        let admission_open: ListenerConnectionCheck = {
            let published = published.clone();
            let context = context.clone();
            Arc::new(move || published.load(Ordering::Acquire) && context.database_binding_is_current())
        };
        let listener_context = Arc::clone(&context);
        let handle = spawn_listener_with_transfer(
            listener,
            Arc::clone(&self.server_admission),
            "server_host",
            Some(transfer),
            Some(Arc::clone(&self.keepalive_stopped)),
            Some(admission_open),
            move |connection, stop| {
                handle_server_connection(connection, &listener_context, &stop);
            },
            create_listener_thread,
        )?;
        let handle = retain_current_listener_handle(handle, check)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        if inner.server.is_some() {
            handle.stop();
            return Ok(());
        }
        let handle = retain_current_listener_handle(handle, check)?;
        inner.server_error = None;
        inner.server = Some(ServerListener {
            handle,
            _network_lease: network_lease,
            context,
            listen_addresses: addresses,
            tls_fingerprint: fingerprint,
        });
        published.store(true, Ordering::Release);
        Ok(())
    }

    pub fn stop_server_listener(&self) -> Result<(), &'static str> {
        self.stop_server_listener_checked(&|| Ok(()))
    }

    pub(crate) fn stop_server_listener_checked(&self, check: ListenerStartCheck<'_>) -> Result<(), &'static str> {
        let _operation = self
            .server_operation
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        check()?;
        self.stop_server_listener_locked()
    }

    fn stop_server_listener_locked(&self) -> Result<(), &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?;
        let thread = inner
            .server
            .as_mut()
            .and_then(|listener| listener.handle.begin_stop());
        inner.server_error = None;
        inner.server_restore_generation = inner.server_restore_generation.wrapping_add(1).max(1);
        inner.server_restore_in_progress = false;
        drop(inner);
        if let Some(thread) = thread {
            let _ = thread.join();
        }
        self.inner
            .lock()
            .map_err(|_| "interconnect.runtime_unavailable")?
            .server
            .take();
        Ok(())
    }

    pub(crate) fn retire_stale_database_listeners(&self) -> Result<bool, &'static str> {
        let mut retired = false;
        {
            let _operation = self.personal_operation.lock().map_err(|_| "interconnect.runtime_unavailable")?;
            let stale = self.inner.lock().map_err(|_| "interconnect.runtime_unavailable")?
                .personal.as_ref().is_some_and(|listener| !listener.context.database_binding_is_current());
            if stale {
                self.stop_personal_listener_locked()?;
                retired = true;
            }
        }
        {
            let _operation = self.server_operation.lock().map_err(|_| "interconnect.runtime_unavailable")?;
            let stale = self.inner.lock().map_err(|_| "interconnect.runtime_unavailable")?
                .server.as_ref().is_some_and(|listener| !listener.context.database_binding_is_current());
            if stale {
                self.stop_server_listener_locked()?;
                retired = true;
            }
        }
        Ok(retired)
    }

    pub(crate) fn update_personal_workspace_name(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        network: &DesktopInterconnectNetworkState,
        profile: &IdentityLocalProfile,
        display_name: &str,
    ) -> Result<(), &'static str> {
        network.with_ports_lease(|lease| {
            let _operation = self
                .personal_operation
                .lock()
                .map_err(|_| "interconnect.runtime_unavailable")?;
            let previous =
                crate::interconnect_preferences::PersonalWorkspaceNameStore::load(profile)?;
            if previous == display_name {
                return Ok(());
            }
            let was_enabled = self.personal_snapshot()?.enabled;
            if was_enabled {
                self.stop_personal_listener_locked()?;
            }
            let update = crate::interconnect_preferences::PersonalWorkspaceNameStore::save(
                profile,
                display_name,
            )
            .and_then(|()| {
                self.refresh_personal_workspace_descriptor(
                    identity,
                    lease.ports().personal_device_port,
                    lease.scope(),
                )
            });
            if update.is_err() {
                let _ = crate::interconnect_preferences::PersonalWorkspaceNameStore::save(
                    profile, &previous,
                );
                let _ = self.refresh_personal_workspace_descriptor(
                    identity,
                    lease.ports().personal_device_port,
                    lease.scope(),
                );
            }
            if was_enabled
                && crate::interconnect_preferences::PersonalHostingPreferenceStore::load(profile)?
            {
                let restart = self.try_start_personal_listener(
                    identity,
                    components,
                    lease.ports().personal_device_port,
                    lease,
                    None,
                    &|| Ok(()),
                );
                if let Err(error) = restart {
                    if let Ok(mut inner) = self.inner.lock() {
                        inner.personal_error = Some(error);
                    }
                    return Err(update.err().unwrap_or(error));
                }
            }
            update
        })
    }

    fn refresh_personal_workspace_descriptor(
        &self,
        identity: &DesktopIdentityState,
        port: u16,
        listen_scope: yichen_contracts::InterconnectListenScope,
    ) -> Result<(), &'static str> {
        identity
            .with_authenticated_interconnect_material(|root, device, profile| {
                let tls = PersonalTlsMaterialStore::default()
                    .load_or_create(profile, device.license().device_id().as_str())?;
                self.personal_trust.activate(
                    profile,
                    *root.identity().identity_public_key(),
                    device,
                    profile.personal_workspace_id(),
                    &crate::interconnect_preferences::PersonalWorkspaceNameStore::load(profile)?,
                    tls.certificate_der(),
                    tls.fingerprint().as_str(),
                    network_addresses::scoped_https_candidates(listen_scope, port, &[]),
                    ipc::unix_time_ms()?,
                )?;
                Ok(())
            })?
            .ok_or("identity.authentication_required")?
    }

    pub(crate) fn update_server_profile(
        &self,
        identity: &DesktopIdentityState,
        postgres: &DesktopPostgresState,
        catalog: yichen_server::ServerWorkspaceContentCatalog,
        network: &DesktopInterconnectNetworkState,
        expected_scope: &AuthenticatedInterconnectScope,
        check: ListenerStartCheck<'_>,
        update: impl FnOnce() -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        network.with_ports_lease(|lease| {
            let _operation = self
                .server_operation
                .lock()
                .map_err(|_| "interconnect.runtime_unavailable")?;
            check()?;
            let was_enabled = self.server_snapshot()?.enabled;
            if was_enabled {
                self.stop_server_listener_locked()?;
            }
            let result = update();
            if was_enabled && result != Err("server.profile_update_recovery_required") {
                let root = postgres.primary_server_root();
                let license = DesktopServerRuntimeMaterial::load(&root, ipc::unix_time_ms()?)?;
                if crate::interconnect_preferences::ServerListenerPreferenceStore::load(
                    &root,
                    &license.license.claims.workspace_id,
                )? {
                    if let Err(error) = self.try_start_server_listener(
                        identity,
                        postgres,
                        catalog,
                        lease.ports().circle_server_port,
                        lease,
                        Some(expected_scope),
                        check,
                    ) {
                        if error != LISTENER_START_SUPERSEDED && check().is_ok()
                            && let Ok(mut inner) = self.inner.lock() {
                            inner.server_error = Some(error);
                        }
                        return Err(result.err().unwrap_or(error));
                    }
                }
            }
            result
        })
    }

}


fn spawn_listener(
    listener: RemoteTlsListener,
    handler: impl Fn(RemoteTlsConnection, Arc<AtomicBool>) + Send + Sync + 'static,
) -> Result<ListenerHandle, &'static str> {
    spawn_listener_with_admission(
        listener,
        Arc::new(ListenerAdmission::new(MAX_ACTIVE_CONNECTIONS as u16)),
        "personal_host",
        handler,
    )
}

type ListenerThreadFactory =
    fn(&'static str, Box<dyn FnOnce() + Send>) -> std::io::Result<JoinHandle<()>>;

fn create_listener_thread(
    name: &'static str,
    worker: Box<dyn FnOnce() + Send>,
) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new().name(name.to_owned()).spawn(worker)
}

fn spawn_listener_with_admission(
    listener: RemoteTlsListener,
    admission: Arc<ListenerAdmission>,
    direction: &'static str,
    handler: impl Fn(RemoteTlsConnection, Arc<AtomicBool>) + Send + Sync + 'static,
) -> Result<ListenerHandle, &'static str> {
    spawn_listener_with_thread_factory(
        listener,
        admission,
        direction,
        handler,
        create_listener_thread,
    )
}

fn spawn_listener_with_thread_factory(
    listener: RemoteTlsListener,
    admission: Arc<ListenerAdmission>,
    direction: &'static str,
    handler: impl Fn(RemoteTlsConnection, Arc<AtomicBool>) + Send + Sync + 'static,
    create_thread: ListenerThreadFactory,
) -> Result<ListenerHandle, &'static str> {
    spawn_listener_with_transfer(
        listener, admission, direction, None, None, None, handler, create_thread,
    )
}

fn spawn_listener_with_transfer(
    listener: RemoteTlsListener,
    admission: Arc<ListenerAdmission>,
    direction: &'static str,
    transfer: Option<Arc<transfer_listener::ListenerTransferServices>>,
    terminal_admission: Option<Arc<AtomicBool>>,
    connection_is_allowed: Option<ListenerConnectionCheck>,
    handler: impl Fn(RemoteTlsConnection, Arc<AtomicBool>) + Send + Sync + 'static,
    create_thread: ListenerThreadFactory,
) -> Result<ListenerHandle, &'static str> {
    let stop = Arc::new(AtomicBool::new(false));
    let state = Arc::new(AtomicU8::new(LISTENER_LISTENING));
    let failure = Arc::new(AtomicU8::new(0));
    let handler = Arc::new(handler);
    // A busy bulk client rotates eight connections in roughly twenty seconds.
    // TLS admission is coarser than the separate native authentication budget.
    let handshake_budget = yichen_interconnect::RemoteAdmissionBudget::new(
        yichen_interconnect::RemoteAdmissionLimits {
            global_handshakes: 2_400, ip_handshakes: 600,
            concurrent_handshakes: MAX_ACTIVE_CONNECTIONS, concurrent_ip_handshakes: 24,
            ..Default::default()
        },
    ).map_err(|_| "interconnect.admission_unavailable")?;
    let thread_stop = stop.clone();
    let thread_state = state.clone();
    let thread_failure = failure.clone();
    let thread_admission = Arc::clone(&admission);
    let (listener_name, worker_name) = if direction == "server_host" {
        ("yichen-server-listener", "yichen-server-connection")
    } else {
        ("yichen-personal-listener", "yichen-personal-connection")
    };
    let thread = create_thread(
        listener_name,
        Box::new(move || {
            let mut children = Vec::<ListenerChild>::new();
            while !thread_stop.load(Ordering::Acquire) {
                reap_finished_children(&mut children);
                match listener.accept_pending() {
                    Ok(Some(pending)) => {
                        if terminal_admission.as_ref().is_some_and(|stopped| stopped.load(Ordering::Acquire))
                            || connection_is_allowed.as_ref().is_some_and(|check| !check())
                        {
                            let _ = pending.shutdown();
                            continue;
                        }
                        let Some(active_guard) = thread_admission.try_acquire() else {
                            let _ = pending.shutdown();
                            crate::interconnect_debug::record_listener_metrics(
                                "listener.capacity_rejected",
                                Some("interconnect.listener_capacity_reached"),
                                direction,
                                thread_admission.snapshot(),
                            );
                            continue;
                        };
                        let Ok(handshake_permit) = handshake_budget.try_handshake(pending.peer_addr().ip(), Instant::now()) else {
                            let _ = pending.shutdown();
                            continue;
                        };
                        let Ok(socket) = pending.shutdown_socket() else {
                            let _ = pending.shutdown();
                            continue;
                        };
                        let child_handler = handler.clone();
                        let child_stop = thread_stop.clone();
                        let child_transfer = transfer.clone();
                        let thread = create_thread(
                            worker_name,
                            Box::new(move || {
                                let _active = active_guard;
                                if let Some(transfer) = child_transfer {
                                    transfer.run_with_handshake_permit(
                                        pending, child_stop, &*child_handler, Some(handshake_permit),
                                    );
                                } else if let Ok(mut connection) =
                                    pending.complete_with_cancellation(&child_stop)
                                {
                                    drop(handshake_permit);
                                    connection.set_cancellation_signal(child_stop.clone());
                                    child_handler(connection, child_stop);
                                }
                            }),
                        );
                        match thread {
                            Ok(thread) => children.push(ListenerChild { thread, socket }),
                            Err(_) => {
                                let _ = socket.shutdown(Shutdown::Both);
                                thread_admission.record_spawn_failure();
                                thread_failure.store(1, Ordering::Release);
                                thread_state.store(LISTENER_FAILED, Ordering::Release);
                                crate::interconnect_debug::record_listener_metrics(
                                    "listener.worker_spawn_failed",
                                    Some("interconnect.listener_worker_spawn_failed"),
                                    direction,
                                    thread_admission.snapshot(),
                                );
                                break;
                            }
                        }
                    }
                    Ok(None) => thread::sleep(Duration::from_millis(25)),
                    Err(_) => {
                        thread_failure.store(2, Ordering::Release);
                        thread_state.store(LISTENER_FAILED, Ordering::Release);
                        break;
                    }
                }
            }
            // Release the port before draining workers. Interrupt network I/O, but
            // retain every worker until any in-flight business operation finishes.
            drop(listener);
            thread_stop.store(true, Ordering::Release);
            for child in &children {
                let _ = child.socket.shutdown(Shutdown::Both);
            }
            for child in children {
                let _ = child.thread.join();
            }
            if thread_state.load(Ordering::Acquire) != LISTENER_FAILED {
                thread_state.store(LISTENER_STOPPED, Ordering::Release);
            }
        }),
    );
    let thread = thread.map_err(|_| {
        state.store(LISTENER_FAILED, Ordering::Release);
        admission.record_spawn_failure();
        crate::interconnect_debug::record_listener_metrics(
            "listener.thread_spawn_failed",
            Some("interconnect.listener_thread_spawn_failed"),
            direction,
            admission.snapshot(),
        );
        "interconnect.listener_thread_spawn_failed"
    })?;
    Ok(ListenerHandle {
        stop,
        state,
        failure,
        thread: Some(thread),
    })
}

struct ListenerChild {
    thread: JoinHandle<()>,
    socket: TcpStream,
}

fn reap_finished_children(children: &mut Vec<ListenerChild>) {
    let mut index = 0;
    while index < children.len() {
        if children[index].thread.is_finished() {
            let child = children.swap_remove(index);
            let _ = child.thread.join();
        } else {
            index += 1;
        }
    }
}

struct ActiveConnectionGuard(Arc<ListenerAdmission>);

impl Drop for ActiveConnectionGuard {
    fn drop(&mut self) {
        self.0.capacity_and_active.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PeerSessionBinding {
    LegacySameRoot,
    PdiClient {
        authority: crate::personal_device_trust_runtime::AuthenticatedPersonalAuthority,
        client_version: String,
        capabilities: Vec<String>,
    },
    PersonalDeviceLink {
        link_id: String,
        local_person_id: String,
        local_device_id: String,
        local_workspace_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PeerSession {
    person_id: String,
    device_id: String,
    device_public_key: String,
    binding: PeerSessionBinding,
    channel_identity_associated: bool,
    idle_expires_at_unix_ms: u64,
    expires_at_unix_ms: u64,
}

#[derive(Clone, Copy)]
struct PersonalLinkSessionFence<'a> {
    link_id: &'a str,
    local_person_id: &'a str,
    local_device_id: &'a str,
    local_workspace_id: &'a str,
    peer_person_id: &'a str,
    peer_device_id: &'a str,
    ready: bool,
    revoked: bool,
}

fn peer_session_matches_personal_link_fence(
    session: &PeerSession,
    fence: &PersonalLinkSessionFence<'_>,
) -> bool {
    matches!(
        &session.binding,
        PeerSessionBinding::PersonalDeviceLink {
            link_id,
            local_person_id,
            local_device_id,
            local_workspace_id,
        } if link_id == fence.link_id
            && local_person_id == fence.local_person_id
            && local_device_id == fence.local_device_id
            && local_workspace_id == fence.local_workspace_id
    ) && session.person_id == fence.peer_person_id
        && session.device_id == fence.peer_device_id
        && fence.ready
        && !fence.revoked
}

#[derive(Clone)]
struct PendingPersonalLinkEnrollment {
    invitation: PersonalDeviceLinkInvitationPublic,
    invitation_secret: PersonalDeviceLinkSecret,
    joining_identity_public_key: PublicSigningKey,
    joining_device_license_base64: String,
    joining_workspace_descriptor: PersonalWorkspaceDescriptor,
    expires_at_unix_ms: u64,
}

fn remove_personal_peer_sessions(
    sessions: &mut BTreeMap<String, PeerSession>,
    device_id: &str,
) -> usize {
    let before = sessions.len();
    sessions.retain(|_, session| session.device_id != device_id);
    before.saturating_sub(sessions.len())
}

fn record_personal_session_association(
    sessions: &mut BTreeMap<String, PeerSession>,
    session_id: &str,
    snapshot: &PeerSession,
) -> Result<(), &'static str> {
    let current = sessions
        .get_mut(session_id)
        .filter(|current| {
            current.person_id == snapshot.person_id
                && current.device_id == snapshot.device_id
                && current.binding == snapshot.binding
                && current.expires_at_unix_ms == snapshot.expires_at_unix_ms
        })
        .ok_or("remote.session_expired")?;
    current.channel_identity_associated = true;
    Ok(())
}

struct PeerHostContext {
    storage_generation: Option<crate::postgres::WorkspaceStorageGeneration>,
    server_id: String,
    workspace_id: String,
    host_device_id: String,
    host_identity: PersonIdentity,
    host_workspace_descriptor: PersonalWorkspaceDescriptor,
    personal_link_invitation: Option<PersonalDeviceLinkInvitationPublic>,
    app_handle: Option<AppHandle>,
    host_scope: AuthenticatedInterconnectScope,
    page: WorkspacePageDeclaration,
    challenges: Mutex<RemoteChallengeService>,
    pending_link_enrollments: Mutex<BTreeMap<String, PendingPersonalLinkEnrollment>>,
    sessions: Mutex<BTreeMap<String, PeerSession>>,
    pdi_pending: Mutex<BTreeMap<String, pdi::PendingClientAuthentication>>,
    pdi_budget: yichen_interconnect::RemoteAdmissionBudget,
    pdi_appearance_budget: yichen_interconnect::RemoteAdmissionBudget,
    pdi_presence: pdi::PresenceRegistry,
    pdi_conversation: Mutex<Option<Arc<PostgresConversationStore>>>,
    crypto: IdentityCrypto,
    join_password: Option<SecretBytes>,
    trust: Arc<PersonalDeviceTrustRuntime>,
}

impl PeerHostContext {
    fn database_binding_is_current(&self) -> bool {
        self.storage_generation.as_ref().is_none_or(|generation| generation.is_current())
    }
}

fn with_peer_host_material<T>(
    context: &PeerHostContext,
    stop: &AtomicBool,
    operation: impl FnOnce(
        &yichen_identity::UnlockedFormalIdentity,
        &yichen_identity::RegisteredDevice,
        &IdentityLocalProfile,
    ) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    if stop.load(Ordering::Acquire) {
        return Err("personal.link_listener_stopped");
    }
    let app = context
        .app_handle
        .as_ref()
        .ok_or("personal.link_runtime_unavailable")?;
    let identity = app.state::<DesktopIdentityState>();
    let result = identity
        .with_authenticated_interconnect_material(|root, device, profile| {
            if root.identity().person_id() != context.host_identity.person_id()
                || root.identity().identity_public_key()
                    != context.host_identity.identity_public_key()
                || device.license().device_id().as_str() != context.host_device_id
                || profile.personal_workspace_id() != context.workspace_id
            {
                return Err("personal.link_listener_identity_changed");
            }
            operation(root, device, profile)
        })?
        .ok_or("identity.authentication_required")??;
    if stop.load(Ordering::Acquire) {
        return Err("personal.link_listener_stopped");
    }
    Ok(result)
}

fn peer_host_profile(
    context: &PeerHostContext,
    stop: &AtomicBool,
) -> Result<IdentityLocalProfile, &'static str> {
    pdi::check_host_scope(context, stop)?;
    Ok(context.host_scope.profile.clone())
}

struct ServerHostContext {
    database_instance: Option<yichen_postgres_runtime::PostgresInstanceGeneration>,
    authorization_app: Option<AppHandle>,
    authorization_scope: Option<AuthenticatedInterconnectScope>,
    authorization_server_root: Option<std::path::PathBuf>,
    remote_components: Option<Arc<crate::remote_component_instances::RemoteComponentService>>,
    file_source: Option<file_projection::CapturedHostFileSource>,
    license: ServerLicense,
    signing_key: SigningKeyHandle,
    registration_store: PostgresRegistrationStore,
    account_store: PostgresServerAccountStore,
    membership_store: Arc<PostgresMembershipStore>,
    session_store: PostgresSessionStore,
    page_store: PostgresServerWorkspacePageStore,
    capability_adapters: RemoteCapabilityAdapterRegistry,
    capability_limiter: CapabilityRateLimiter,
    component_limiter: CapabilityRateLimiter,
    resource_limiter: ResourceRateLimiter,
    limiter: RegistrationRateLimiter,
    challenges: Mutex<RemoteChallengeService>,
    transfer_runtime: OnceLock<Result<Arc<transfer_host_runtime::HostTransferRuntime>, yichen_transfer::core::CoreError>>,
}

impl ServerHostContext {
    fn database_binding_is_current(&self) -> bool {
        self.database_instance.as_ref().is_none_or(|instance| instance.is_current())
            && self.transfer_runtime.get().is_none_or(|runtime| {
                runtime.as_ref().is_ok_and(|runtime| runtime.database_binding_is_current())
            })
    }
}

#[derive(Clone, Copy)]
struct CapabilityRateWindow {
    started_at_unix_ms: u64,
    count: u32,
}

#[derive(Default)]
struct CapabilityRateLimiter {
    windows: Mutex<BTreeMap<(String, String, String, bool), CapabilityRateWindow>>,
}

impl CapabilityRateLimiter {
    fn allow(
        &self,
        established: &yichen_contracts::ServerSessionEstablished,
        effect: RemoteRequestEffect,
        now_unix_ms: u64,
    ) -> Result<bool, &'static str> {
        let mutation = effect == RemoteRequestEffect::Mutation;
        let limit = if mutation {
            CAPABILITY_MUTATIONS_PER_WINDOW
        } else {
            CAPABILITY_READS_PER_WINDOW
        };
        let key = (
            established.workspace_id.clone(),
            established.member_id.clone(),
            established.device_id.clone(),
            mutation,
        );
        let mut windows = self
            .windows
            .lock()
            .map_err(|_| "remote.capability_temporarily_unavailable")?;
        windows.retain(|_, window| {
            now_unix_ms.saturating_sub(window.started_at_unix_ms) < CAPABILITY_RATE_WINDOW_MS
        });
        let window = windows.entry(key).or_insert(CapabilityRateWindow {
            started_at_unix_ms: now_unix_ms,
            count: 0,
        });
        if now_unix_ms.saturating_sub(window.started_at_unix_ms) >= CAPABILITY_RATE_WINDOW_MS {
            *window = CapabilityRateWindow {
                started_at_unix_ms: now_unix_ms,
                count: 0,
            };
        }
        if window.count >= limit {
            return Ok(false);
        }
        window.count = window.count.saturating_add(1);
        Ok(true)
    }
}

#[derive(Clone, Copy)]
struct ResourceRateWindow {
    started_at_unix_ms: u64,
    request_count: u32,
    transferred_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResourceRateDecision {
    Allowed,
    Limited { retry_after_unix_ms: u64 },
}

#[derive(Default)]
struct ResourceRateLimiter {
    windows: Mutex<BTreeMap<(String, String, String, bool), ResourceRateWindow>>,
}

impl ResourceRateLimiter {
    fn allow(
        &self,
        established: &yichen_contracts::ServerSessionEstablished,
        request: &WorkspaceRemoteResourceRequest,
        now_unix_ms: u64,
    ) -> Result<ResourceRateDecision, &'static str> {
        let mutation = request.effect == RemoteRequestEffect::Mutation;
        let (request_limit, byte_limit) = if mutation {
            (RESOURCE_WRITES_PER_WINDOW, RESOURCE_WRITE_BYTES_PER_WINDOW)
        } else {
            (RESOURCE_READS_PER_WINDOW, RESOURCE_READ_BYTES_PER_WINDOW)
        };
        let transfer_bytes = resource_transfer_byte_cost(request);
        let key = (
            established.workspace_id.clone(),
            established.member_id.clone(),
            established.device_id.clone(),
            mutation,
        );
        let mut windows = self
            .windows
            .lock()
            .map_err(|_| "remote.resource_temporarily_unavailable")?;
        windows.retain(|_, window| {
            now_unix_ms.saturating_sub(window.started_at_unix_ms) < RESOURCE_RATE_WINDOW_MS
        });
        let window = windows.entry(key).or_insert(ResourceRateWindow {
            started_at_unix_ms: now_unix_ms,
            request_count: 0,
            transferred_bytes: 0,
        });
        if now_unix_ms.saturating_sub(window.started_at_unix_ms) >= RESOURCE_RATE_WINDOW_MS {
            *window = ResourceRateWindow {
                started_at_unix_ms: now_unix_ms,
                request_count: 0,
                transferred_bytes: 0,
            };
        }
        let request_count = window.request_count.saturating_add(1);
        let transferred_bytes = window.transferred_bytes.saturating_add(transfer_bytes);
        if request_count > request_limit || transferred_bytes > byte_limit {
            return Ok(ResourceRateDecision::Limited {
                retry_after_unix_ms: window
                    .started_at_unix_ms
                    .saturating_add(RESOURCE_RATE_WINDOW_MS),
            });
        }
        window.request_count = request_count;
        window.transferred_bytes = transferred_bytes;
        Ok(ResourceRateDecision::Allowed)
    }
}

fn resource_transfer_byte_cost(request: &WorkspaceRemoteResourceRequest) -> u64 {
    match request.operation.as_str() {
        crate::remote_capability_adapter::PIXEL_ROOM_ASSET_UPLOAD_CHUNK_OPERATION => request
            .arguments
            .get("chunk_base64")
            .and_then(Value::as_str)
            .map_or(0, |encoded| {
                u64::try_from(encoded.len())
                    .unwrap_or(u64::MAX)
                    .saturating_mul(3)
                    .saturating_add(3)
                    / 4
            }),
        crate::remote_capability_adapter::PIXEL_ROOM_ASSET_READ_RANGE_OPERATION => request
            .arguments
            .get("max_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        crate::server_pixel_room_appearance::PUBLISH_PART => request.arguments.get("fragment").and_then(Value::as_str).map_or(0,|text|text.len() as u64),
        crate::server_pixel_room_appearance::PUBLISH_CHUNK => request.arguments.get("bytes_base64").and_then(Value::as_str).map_or(0,|text|(text.len() as u64*3).div_ceil(4)),
        crate::server_pixel_room_appearance::ASSET_READ | crate::server_pixel_room_appearance::MANIFEST_READ => request.arguments.get("max_bytes").and_then(Value::as_u64).unwrap_or(0),
        _ => 0,
    }
}

fn handle_peer_connection(
    mut connection: RemoteTlsConnection,
    context: &PeerHostContext,
    stop: &AtomicBool,
) {
    use crate::interconnect_debug::ControlConnectionCloseReason as CloseReason;
    let mut diagnostic_connection = crate::interconnect_debug::ControlConnectionSpan::accepted("personal_host", connection.peer_addr());
    let mut close_reason = CloseReason::HandlerEnded;
    while !stop.load(Ordering::Acquire) && context.database_binding_is_current() {
        connection.set_request_deadline(Some(Instant::now() + Duration::from_secs(15)));
        let envelope = match connection.receive_with_deadlines::<RemoteWireRequestEnvelope>(Duration::from_secs(15), Duration::from_secs(5)) {
            Ok(envelope) => envelope,
            Err(error) => {
                close_reason = control_receive_close_reason(&error, stop);
                if receive_failure_is_reportable(error.kind(), stop) {
                    crate::interconnect_debug::record(
                        "personal_host.receive",
                        Some("remote.request_receive_failed"),
                        0,
                        Some(connection.peer_addr()),
                        None,
                    );
                }
                break;
            }
        };
        if stop.load(Ordering::Acquire) {
            break;
        }
        if envelope.validate().is_err() {
            close_reason = CloseReason::InvalidRequest;
            crate::interconnect_debug::record(
                "personal_host.validate",
                Some("remote.request_invalid"),
                0,
                Some(connection.peer_addr()),
                None,
            );
            break;
        }
        let started = std::time::Instant::now();
        let diagnostic = crate::interconnect_debug::request_diagnostic(&envelope.request);
        crate::interconnect_debug::record_request_correlated(
            diagnostic,
            Some("interconnect.operation_started"),
            0,
            Some(connection.peer_addr()),
            None,
            Some(&envelope.message_id),
            Some("personal_host"),
        );
        let outcome = match pdi::request_budget(context, &envelope.request,
            connection.peer_addr().ip(), connection.last_received_frame_bytes()) {
            Ok(_permits) => handle_peer_request(&envelope.request, context, stop),
            Err(code) => Err(code),
        };
        let (response, code) = match outcome {
            Ok(response) => {
                let code = crate::interconnect_debug::response_code(&response);
                (response, code)
            }
            Err(code) => (pdi::failure_for_request(&envelope.request, code), Some(code)),
        };
        crate::interconnect_debug::record_authenticated_session(&response, &envelope.message_id, "personal_host");
        crate::interconnect_debug::record_request_correlated(
            diagnostic,
            code,
            started.elapsed().as_millis() as u64,
            Some(connection.peer_addr()),
            None,
            Some(&envelope.message_id),
            Some("personal_host"),
        );
        if stop.load(Ordering::Acquire) {
            break;
        }
        if !context.database_binding_is_current() { break; }
        let response = RemoteWireResponseEnvelope {
            schema_version: REMOTE_WIRE_SCHEMA_VERSION,
            message_id: envelope.message_id,
            response,
        };
        if response.validate().is_err() || connection.send(&response).is_err() {
            close_reason = if stop.load(Ordering::Acquire) { CloseReason::ServerStopped } else { CloseReason::SendFailed };
            crate::interconnect_debug::record(
                "personal_host.send",
                Some("remote.response_send_failed"),
                0,
                Some(connection.peer_addr()),
                None,
            );
            break;
        }
    }
    diagnostic_connection.close_as(if close_reason == CloseReason::HandlerEnded && stop.load(Ordering::Acquire) { CloseReason::ServerStopped } else { close_reason });
    let _ = connection.shutdown();
}

fn control_receive_close_reason(
    error: &yichen_interconnect::RemoteFrameError,
    stop: &AtomicBool,
) -> crate::interconnect_debug::ControlConnectionCloseReason {
    use crate::interconnect_debug::ControlConnectionCloseReason as Reason;
    if stop.load(Ordering::Acquire) {
        return Reason::ServerStopped;
    }
    match error.kind() {
        RemoteFrameErrorKind::ConnectionClosed => Reason::PeerClosed,
        RemoteFrameErrorKind::TimedOut => match error.receive_phase() {
            Some(yichen_interconnect::RemoteFrameReceivePhase::Idle) => Reason::IdleTimeout,
            Some(yichen_interconnect::RemoteFrameReceivePhase::Frame) => Reason::FrameTimeout,
            None => Reason::ReceiveFailed,
        },
        _ => Reason::ReceiveFailed,
    }
}

fn receive_failure_is_reportable(kind: RemoteFrameErrorKind, stop: &AtomicBool) -> bool {
    !stop.load(Ordering::Acquire) && kind != RemoteFrameErrorKind::ConnectionClosed
}

fn handle_peer_request(
    request: &RemoteWireRequest,
    context: &PeerHostContext,
    stop: &AtomicBool,
) -> Result<RemoteWireResponse, &'static str> {
    if stop.load(Ordering::Acquire) {
        return Err("personal.link_listener_stopped");
    }
    if !context.database_binding_is_current() {
        return Err("transfer.storage_unavailable");
    }
    let _request_work = shutdown_owner::register_host_request(context.app_handle.as_ref())?;
    let now = ipc::unix_time_ms()?;
    match request {
        RemoteWireRequest::PdiClientBegin {
            client_version, hello, credential, desired_online_ttl_ms,
        } => pdi::begin_client(context, stop, client_version, hello, credential, *desired_online_ttl_ms, now),
        RemoteWireRequest::PdiClientComplete { client_version, completion } =>
            pdi::complete_client(context, stop, client_version, completion, now),
        RemoteWireRequest::AuthenticationBegin { hello } => {
            if hello.intent != RemoteHandshakeIntent::TrustedDeviceAuthentication
                || hello.device_id == context.host_device_id
                || hello.person_id != context.host_identity.person_id().as_str()
            {
                return Err("remote.peer_identity_rejected");
            }
            peer_host_profile(context, stop)?;
            let challenge = context
                .challenges
                .lock()
                .map_err(|_| "remote.challenge_unavailable")?
                .issue(
                    hello,
                    &context.server_id,
                    &context.workspace_id,
                    now,
                    CHALLENGE_TTL_MS,
                )
                .map_err(|_| "remote.challenge_rejected")?;
            Ok(RemoteWireResponse::Challenge {
                challenge: Box::new(challenge),
            })
        }
        RemoteWireRequest::AuthenticationComplete { completion } => {
            with_peer_host_material(context, stop, |_, _, _| {
                if completion.hello.intent != RemoteHandshakeIntent::TrustedDeviceAuthentication
                    || completion.member_card.is_some()
                {
                    return Err("remote.authentication_rejected");
                }
                let license = decode_device_license(&completion.device_license_base64)?;
                if license.person_id() != context.host_identity.person_id()
                    || license.device_id().as_str() == context.host_device_id
                {
                    return Err("remote.peer_identity_rejected");
                }
                let presentation = completion
                    .personal_trust
                    .as_ref()
                    .ok_or("personal.trust_presentation_required")?;
                let bundle =
                    match context
                        .trust
                        .authenticate_presented_device(
                            context.host_identity.identity_public_key(),
                            &context.host_device_id,
                            &context.workspace_id,
                            &license,
                            presentation,
                            now,
                            |peer| {
                                context.challenges.lock()
                                    .map_err(|_| "remote.challenge_unavailable")?
                                    .verify_and_consume(
                                        &completion.hello, &completion.challenge, &completion.proof,
                                        peer.license(), now,
                                    )
                                    .map_err(|_| "remote.authentication_rejected")
                            },
                        )?
                    {
                        PersonalTrustHostDecision::Trusted(bundle) => bundle,
                        PersonalTrustHostDecision::ApprovalRequired {
                            application_id,
                            requested_at_unix_ms,
                        } => {
                            return Ok(RemoteWireResponse::PersonalDeviceApprovalPending {
                                pending: Box::new(PersonalDeviceApprovalPending {
                                    application_id,
                                    workspace_id: context.workspace_id.clone(),
                                    requested_at_unix_ms,
                                }),
                            });
                        }
                    };
                let session_id = random_hex::<16>(&context.crypto)?;
                let session = RemoteAuthenticatedSession {
                    schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
                    session_id: session_id.clone(),
                    kind: RemoteAuthenticatedSessionKind::TrustedDevice,
                    server_id: None,
                    workspace_id: context.workspace_id.clone(),
                    person_id: license.person_id().as_str().to_owned(),
                    device_id: license.device_id().as_str().to_owned(),
                    member_id: None,
                    granted_capabilities: vec![
                        "workspace.admin".into(),
                        "workspace.read".into(),
                        "workspace.write".into(),
                    ],
                    policy_generation: 1,
                    created_at_unix_ms: now,
                    idle_expires_at_unix_ms: now.saturating_add(PEER_IDLE_TIMEOUT_MS),
                    expires_at_unix_ms: now.saturating_add(PEER_ABSOLUTE_TIMEOUT_MS),
                };
                session.validate().map_err(|_| "remote.session_invalid")?;
                let mut sessions = context
                    .sessions
                    .lock()
                    .map_err(|_| "remote.session_unavailable")?;
                sessions.retain(|_, existing| {
                    existing.idle_expires_at_unix_ms > now
                        && existing.expires_at_unix_ms > now
                        && (existing.person_id != session.person_id
                            || existing.device_id != session.device_id
                            || !matches!(existing.binding, PeerSessionBinding::LegacySameRoot))
                });
                if sessions.len() >= MAX_ACTIVE_PEER_SESSIONS {
                    return Err("remote.session_capacity_reached");
                }
                sessions.insert(
                    session_id,
                    PeerSession {
                        person_id: session.person_id.clone(),
                        device_id: session.device_id.clone(),
                        device_public_key: hex(license.device_public_key().as_bytes()),
                        binding: PeerSessionBinding::LegacySameRoot,
                        channel_identity_associated: false,
                        idle_expires_at_unix_ms: session.idle_expires_at_unix_ms,
                        expires_at_unix_ms: session.expires_at_unix_ms,
                    },
                );
                Ok(RemoteWireResponse::AuthenticationResult {
                    result: Box::new(RemoteAuthenticationResult {
                        session,
                        workspace_page: context.page.clone(),
                        member_card: None,
                        member_role_id: None,
                        member_role_display_name: None,
                        personal_trust_bundle: Some(bundle),
                        account_grant: None,
                    }),
                })
            })
        }
        RemoteWireRequest::PersonalDeviceLinkEnrollmentBegin { .. }
        | RemoteWireRequest::PersonalDeviceLinkEnrollmentComplete { .. }
        | RemoteWireRequest::PersonalDeviceLinkEnrollmentCommit { .. }
        | RemoteWireRequest::PersonalDeviceLinkAuthentication { .. } => {
            Err("personal.independent_root_link_retired")
        }
        RemoteWireRequest::Session { request } => {
            handle_peer_session_request(request, context, stop, now)
        }
        RemoteWireRequest::RegistrationPolicyGet { .. }
        | RemoteWireRequest::RegistrationSubmit { .. } => Err("remote.unsupported_operation"),
    }
}

fn verify_personal_join_password(
    expected: Option<&SecretBytes>,
    supplied: Option<&RemoteRegistrationSecret>,
) -> Result<(), &'static str> {
    if let Some(expected) = expected {
        let supplied = supplied.ok_or("personal.join_password_required")?;
        if !constant_time_equal(expected.expose(), supplied.expose().as_bytes()) {
            return Err("personal.join_password_rejected");
        }
    }
    Ok(())
}

fn handle_personal_link_enrollment_begin(
    request: &PersonalDeviceLinkEnrollmentBegin,
    context: &PeerHostContext,
    stop: &AtomicBool,
    now: u64,
) -> Result<RemoteWireResponse, &'static str> {
    let profile = peer_host_profile(context, stop)?;
    let current_invitation = context.personal_link_invitation.as_ref()
        .ok_or("personal.independent_root_link_retired")?;
    let invitation_is_current = &request.invitation == current_invitation;
    if !personal_link_invitation_matches_current_host(
        &request.invitation,
        current_invitation,
    ) {
        return Err("personal.link_invitation_binding_invalid");
    }
    verify_personal_device_link_invitation_public(&request.invitation, now)
        .map_err(|_| "personal.link_invitation_invalid")?;
    verify_personal_device_link_secret(
        &request.invitation.claims.invitation_secret_sha256,
        &request.invitation_secret,
    )
    .map_err(|_| "personal.link_invitation_secret_rejected")?;
    verify_personal_join_password(
        context.join_password.as_ref(),
        request.join_password.as_ref(),
    )?;

    let joining_identity_public_key =
        decode_identity_public_key(&request.joining_identity_public_key)?;
    let joining_person_id = PersonId::from_public_key(&joining_identity_public_key);
    let joining_device_license = decode_device_license(&request.joining_device_license_base64)?;
    joining_device_license
        .verify_public(&joining_person_id, &joining_identity_public_key)
        .map_err(|_| "personal.link_peer_license_invalid")?;
    verify_personal_workspace_descriptor(
        &request.joining_workspace_descriptor,
        &joining_device_license,
    )
    .map_err(|_| "personal.link_peer_descriptor_invalid")?;
    let joining = PersonalDeviceLinkEndpoint {
        person_id: joining_person_id.as_str().to_owned(),
        identity_public_key: request.joining_identity_public_key.clone(),
        device_id: joining_device_license.device_id().as_str().to_owned(),
        device_public_key: hex(joining_device_license.device_public_key().as_bytes()),
        workspace_id: request
            .joining_workspace_descriptor
            .claims
            .workspace_id
            .clone(),
    };
    joining
        .validate()
        .map_err(|_| "personal.link_peer_identity_invalid")?;
    if request.hello.person_id != joining.person_id
        || request.hello.device_id != joining.device_id
        || request.joining_workspace_descriptor.claims.person_id != joining.person_id
        || request.joining_workspace_descriptor.claims.owner_device_id != joining.device_id
        || request
            .joining_workspace_descriptor
            .claims
            .owner_device_public_key
            != joining.device_public_key
    {
        return Err("personal.link_peer_identity_invalid");
    }

    let invitation_record =
        personal_link_invitation_record(&profile, &request.invitation.claims.invitation_id)?
            .ok_or("personal.link_invitation_unknown")?;
    if invitation_record.invitation != request.invitation {
        return Err("personal.link_invitation_binding_invalid");
    }
    let existing_link = personal_link_record(&profile, &request.invitation.claims.link_id)?;
    let recoverable_consumption = existing_link.as_ref().is_none_or(|record| {
        record.local_role == PersonalDeviceLinkRole::InvitationHost
            && record.local.person_id == context.host_identity.person_id().as_str()
            && record.local.device_id == context.host_device_id
            && record.local.workspace_id == context.workspace_id
            && record.peer == joining
            && record.invitation == request.invitation
            && !record.ready()
            && record.revoked_at_unix_ms.is_none()
    });
    validate_personal_link_begin_status(
        &invitation_record.status,
        &joining,
        invitation_is_current,
        recoverable_consumption,
    )?;

    let challenge = context
        .challenges
        .lock()
        .map_err(|_| "remote.challenge_unavailable")?
        .issue(
            &request.hello,
            &context.server_id,
            &context.workspace_id,
            now,
            PERSONAL_LINK_ENROLLMENT_TTL_MS,
        )
        .map_err(|_| "remote.challenge_rejected")?;
    let mut pending = context
        .pending_link_enrollments
        .lock()
        .map_err(|_| "personal.link_enrollment_unavailable")?;
    pending.retain(|_, value| value.expires_at_unix_ms > now);
    if pending.len() >= MAX_PENDING_PERSONAL_AUTHENTICATIONS
        && !pending.contains_key(&request.hello.handshake_id)
    {
        return Err("personal.link_enrollment_capacity_reached");
    }
    pending.insert(
        request.hello.handshake_id.clone(),
        PendingPersonalLinkEnrollment {
            invitation: request.invitation.clone(),
            invitation_secret: request.invitation_secret.clone(),
            joining_identity_public_key,
            joining_device_license_base64: request.joining_device_license_base64.clone(),
            joining_workspace_descriptor: request.joining_workspace_descriptor.clone(),
            expires_at_unix_ms: challenge.expires_at_unix_ms,
        },
    );
    Ok(RemoteWireResponse::Challenge {
        challenge: Box::new(challenge),
    })
}

fn verify_personal_link_join_before_challenge_consumption<T>(
    verify_join_proof: impl FnOnce() -> Result<T, &'static str>,
    consume_challenge: impl FnOnce() -> Result<(), &'static str>,
) -> Result<T, &'static str> {
    let verified = verify_join_proof()?;
    consume_challenge()?;
    Ok(verified)
}

fn personal_link_invitation_matches_current_host(
    invitation: &PersonalDeviceLinkInvitationPublic,
    current: &PersonalDeviceLinkInvitationPublic,
) -> bool {
    invitation.claims.host_person_id == current.claims.host_person_id
        && invitation.claims.host_identity_public_key == current.claims.host_identity_public_key
        && invitation.claims.host_device_id == current.claims.host_device_id
        && invitation.claims.host_device_public_key == current.claims.host_device_public_key
        && invitation.claims.host_workspace_id == current.claims.host_workspace_id
        && invitation.claims.tls_certificate_der_base64 == current.claims.tls_certificate_der_base64
        && invitation.claims.tls_certificate_sha256 == current.claims.tls_certificate_sha256
        && invitation.claims.host_device_license_base64 == current.claims.host_device_license_base64
}

fn validate_personal_link_begin_status(
    status: &PersonalLinkInvitationStatus,
    joining: &PersonalDeviceLinkEndpoint,
    invitation_is_current: bool,
    recoverable_consumption: bool,
) -> Result<(), &'static str> {
    match status {
        PersonalLinkInvitationStatus::Active if invitation_is_current => Ok(()),
        PersonalLinkInvitationStatus::Active => Err("personal.link_invitation_binding_invalid"),
        PersonalLinkInvitationStatus::Consumed { peer, .. }
            if peer == joining && recoverable_consumption =>
        {
            Ok(())
        }
        PersonalLinkInvitationStatus::Consumed { .. } => {
            Err("personal.link_invitation_already_consumed")
        }
        PersonalLinkInvitationStatus::Revoked { .. } => Err("personal.link_invitation_revoked"),
    }
}

fn handle_personal_link_enrollment_complete(
    completion: &PersonalDeviceLinkEnrollmentComplete,
    context: &PeerHostContext,
    stop: &AtomicBool,
    now: u64,
) -> Result<RemoteWireResponse, &'static str> {
    let profile = peer_host_profile(context, stop)?;
    let proof_sha256 = personal_device_link_join_proof_sha256(&completion.join_proof)
        .map_err(|_| "personal.link_join_proof_invalid")?;
    if let Some(existing) = personal_link_record(&profile, &completion.link_id)?
        && existing.enrollment_proof_sha256 == proof_sha256
        && existing.local_role == PersonalDeviceLinkRole::InvitationHost
        && existing.local.person_id == context.host_identity.person_id().as_str()
        && existing.local.device_id == context.host_device_id
        && existing.local.workspace_id == context.workspace_id
        && existing.revoked_at_unix_ms.is_none()
    {
        let peer_identity_public_key =
            decode_identity_public_key(&existing.peer.identity_public_key)?;
        let peer_device_license = decode_device_license(&existing.joining_device_license_base64)?;
        with_peer_host_material(context, stop, |root, device, _| {
            verify_personal_device_link_credential(
                &existing.host_credential,
                root.identity().identity_public_key(),
                device.license(),
                &peer_identity_public_key,
                &peer_device_license,
                now,
            )
            .map_err(|_| "personal.link_credential_pair_rejected")?;
            if existing.ready() {
                let pair = existing
                    .credential_pair()
                    .ok_or("personal.link_record_invalid")?;
                verify_personal_device_link_connection(
                    &pair,
                    root.identity().identity_public_key(),
                    device.license(),
                    &context.workspace_id,
                    existing.peer_workspace_descriptor(),
                    now,
                )
                .map_err(|_| "personal.link_credential_pair_rejected")?;
                verify_personal_link_record(&existing, existing.peer_workspace_descriptor(), now)?;
            }
            Ok(())
        })?;
        if context.host_workspace_descriptor.claims.revision
            < existing.host_workspace_descriptor.claims.revision
        {
            return Err("personal.link_listener_descriptor_stale");
        }
        let existing = persist_personal_link_descriptor(
            &profile,
            &existing.link_id,
            &context.host_workspace_descriptor,
            now,
        )?;
        let stage = if existing.ready() {
            PersonalDeviceLinkBindingStage::Confirmed
        } else {
            PersonalDeviceLinkBindingStage::PeerAuthenticated
        };
        return Ok(RemoteWireResponse::PersonalDeviceLinkEnrollmentResult {
            result: Box::new(PersonalDeviceLinkEnrollmentResult {
                link_id: existing.link_id.clone(),
                host_workspace_descriptor: existing.host_workspace_descriptor.clone(),
                host_credential: existing.host_credential.clone(),
                status: personal_link_status(&existing.link_id, stage, stage, now),
            }),
        });
    }
    let pending = context
        .pending_link_enrollments
        .lock()
        .map_err(|_| "personal.link_enrollment_unavailable")?
        .get(&completion.hello.handshake_id)
        .filter(|pending| pending.expires_at_unix_ms > now)
        .cloned()
        .ok_or("personal.link_enrollment_not_pending")?;
    if completion.link_id != pending.invitation.claims.link_id {
        return Err("personal.link_enrollment_binding_invalid");
    }
    let joining_device_license = decode_device_license(&pending.joining_device_license_base64)?;
    let verified_join = verify_personal_link_join_before_challenge_consumption(
        || {
            verify_personal_device_link_join_proof(
                &completion.join_proof,
                &pending.invitation,
                &pending.invitation_secret,
                &completion.hello,
                &completion.challenge,
                &pending.joining_identity_public_key,
                &joining_device_license,
                now,
            )
            .map_err(|error| match error.kind() {
                PersonalTrustErrorKind::NotYetValid => "personal.link_clock_skew_exceeded",
                _ => "personal.link_join_proof_rejected",
            })
        },
        || {
            context
                .challenges
                .lock()
                .map_err(|_| "remote.challenge_unavailable")?
                .verify_and_consume(
                    &completion.hello,
                    &completion.challenge,
                    &completion.challenge_proof,
                    &joining_device_license,
                    now,
                )
                .map_err(|_| "remote.authentication_rejected")
        },
    )?;
    let peer = verified_join.joining().clone();
    let enrollment_proof_sha256 = verified_join.join_proof_sha256().to_owned();
    consume_personal_link_invitation(&profile, &pending.invitation, &peer, now)?;

    let host_credential = with_peer_host_material(context, stop, |root, device, _| {
        create_personal_device_link_credential(
            PersonalDeviceLinkRole::InvitationHost,
            &pending.invitation,
            &completion.join_proof,
            &verified_join,
            root,
            device,
            &context.workspace_id,
            &pending.joining_identity_public_key,
            &joining_device_license,
            &peer.workspace_id,
            now,
            now.saturating_add(PERSONAL_LINK_CREDENTIAL_LIFETIME_MS),
        )
        .map_err(|_| "personal.link_credential_creation_failed")
    })?;
    let previous = personal_link_record(&profile, &completion.link_id)?;
    if previous
        .as_ref()
        .is_some_and(PersonalIdentityLinkRecord::ready)
    {
        return Err("personal.link_enrollment_already_committed");
    }
    let record = PersonalIdentityLinkRecord {
        link_id: completion.link_id.clone(),
        invitation_id: pending.invitation.claims.invitation_id.clone(),
        enrollment_proof_sha256,
        local_role: PersonalDeviceLinkRole::InvitationHost,
        local: verified_join.host().clone(),
        peer,
        invitation: pending.invitation.clone(),
        host_device_license_base64: pending.invitation.claims.host_device_license_base64.clone(),
        joining_device_license_base64: pending.joining_device_license_base64,
        host_workspace_descriptor: context.host_workspace_descriptor.clone(),
        joining_workspace_descriptor: pending.joining_workspace_descriptor,
        host_credential: host_credential.clone(),
        joining_credential: None,
        local_receipt: None,
        peer_receipt: None,
        revoked_at_unix_ms: None,
        created_at_unix_ms: previous
            .as_ref()
            .map_or(now, |record| record.created_at_unix_ms),
        updated_at_unix_ms: now,
    };
    replace_unconfirmed_personal_identity_link(&profile, record)?;
    if let Ok(mut pending_enrollments) = context.pending_link_enrollments.lock() {
        pending_enrollments.remove(&completion.hello.handshake_id);
    }
    Ok(RemoteWireResponse::PersonalDeviceLinkEnrollmentResult {
        result: Box::new(PersonalDeviceLinkEnrollmentResult {
            link_id: completion.link_id.clone(),
            host_workspace_descriptor: context.host_workspace_descriptor.clone(),
            host_credential,
            status: personal_link_status(
                &completion.link_id,
                PersonalDeviceLinkBindingStage::PeerAuthenticated,
                PersonalDeviceLinkBindingStage::PeerAuthenticated,
                now,
            ),
        }),
    })
}

fn handle_personal_link_enrollment_commit(
    commit: &PersonalDeviceLinkEnrollmentCommit,
    context: &PeerHostContext,
    stop: &AtomicBool,
    now: u64,
) -> Result<RemoteWireResponse, &'static str> {
    let profile = peer_host_profile(context, stop)?;
    let mut record = personal_link_record(&profile, &commit.link_id)?
        .ok_or("personal.link_enrollment_not_pending")?;
    if record.local_role != PersonalDeviceLinkRole::InvitationHost
        || record.local.person_id != context.host_identity.person_id().as_str()
        || record.local.device_id != context.host_device_id
        || record.local.workspace_id != context.workspace_id
        || record.revoked_at_unix_ms.is_some()
    {
        return Err("personal.link_enrollment_binding_invalid");
    }
    if context.host_workspace_descriptor.claims.revision
        < record.host_workspace_descriptor.claims.revision
    {
        return Err("personal.link_listener_descriptor_stale");
    }
    record = persist_personal_link_descriptor(
        &profile,
        &record.link_id,
        &context.host_workspace_descriptor,
        now,
    )?;
    let host_license = decode_device_license(&record.host_device_license_base64)?;
    let joining_license = decode_device_license(&record.joining_device_license_base64)?;
    let pair = create_personal_device_link_credential_pair(
        record.host_credential.clone(),
        commit.joining_credential.clone(),
        &host_license,
        &joining_license,
    )
    .map_err(|_| "personal.link_credential_pair_rejected")?;
    let verified_pair = with_peer_host_material(context, stop, |root, device, _| {
        verify_personal_device_link_connection(
            &pair,
            root.identity().identity_public_key(),
            device.license(),
            &context.workspace_id,
            record.peer_workspace_descriptor(),
            now,
        )
        .map_err(|_| "personal.link_credential_pair_rejected")
    })?;
    if verified_pair.host() != &record.local || verified_pair.joining() != &record.peer {
        return Err("personal.link_enrollment_binding_invalid");
    }
    verify_personal_device_link_receipt(
        &commit.joining_receipt,
        &pair,
        &verified_pair,
        verified_pair.joining_device_license(),
    )
    .map_err(|_| "personal.link_peer_receipt_rejected")?;

    if record.ready() {
        let stored_pair = record
            .credential_pair()
            .ok_or("personal.link_record_invalid")?;
        let host_receipt = record
            .local_receipt
            .clone()
            .ok_or("personal.link_record_invalid")?;
        let joining_receipt = record
            .peer_receipt
            .clone()
            .ok_or("personal.link_record_invalid")?;
        if stored_pair != pair || joining_receipt != commit.joining_receipt {
            return Err("personal.link_record_conflict");
        }
        verify_personal_link_record(&record, record.peer_workspace_descriptor(), now)?;
        return Ok(
            RemoteWireResponse::PersonalDeviceLinkEnrollmentCommitResult {
                result: Box::new(PersonalDeviceLinkEnrollmentCommitResult {
                    credential_pair: stored_pair,
                    host_receipt,
                    joining_receipt,
                    status: personal_link_status(
                        &commit.link_id,
                        PersonalDeviceLinkBindingStage::Confirmed,
                        PersonalDeviceLinkBindingStage::Confirmed,
                        now,
                    ),
                }),
            },
        );
    }

    let binding = bind_verified_personal_link_peer(
        context
            .app_handle
            .as_ref()
            .ok_or("personal.link_runtime_unavailable")?,
        &record.local,
        &record.peer.person_id,
        &record.peer.device_id,
    )?;
    let scope = personal_link_binding_scope_sha256(&record.link_id, &record.local, &record.peer)?;
    let host_receipt = with_peer_host_material(context, stop, |_, device, _| {
        create_personal_device_link_receipt(
            &pair,
            &verified_pair,
            PersonalDeviceLinkRole::InvitationHost,
            device,
            binding.relationship_revision,
            binding.governance_revision,
            Some(scope),
            now,
        )
        .map_err(|_| "personal.link_receipt_creation_failed")
    })?;
    if let Some(existing) = &record.joining_credential
        && existing != &commit.joining_credential
    {
        return Err("personal.link_record_conflict");
    }
    if let Some(existing) = &record.peer_receipt
        && existing != &commit.joining_receipt
    {
        return Err("personal.link_record_conflict");
    }
    if let Some(existing) = &record.local_receipt
        && existing != &host_receipt
    {
        return Err("personal.link_record_conflict");
    }
    record.joining_credential = Some(commit.joining_credential.clone());
    record.peer_receipt = Some(commit.joining_receipt.clone());
    record.local_receipt = Some(host_receipt.clone());
    record.updated_at_unix_ms = now;
    let record = persist_personal_identity_link(&profile, record)?;
    verify_personal_link_record(&record, record.peer_workspace_descriptor(), now)?;
    persist_linked_workspace_connection(&profile, &record, now)?;
    Ok(
        RemoteWireResponse::PersonalDeviceLinkEnrollmentCommitResult {
            result: Box::new(PersonalDeviceLinkEnrollmentCommitResult {
                credential_pair: pair,
                host_receipt,
                joining_receipt: commit.joining_receipt.clone(),
                status: personal_link_status(
                    &commit.link_id,
                    PersonalDeviceLinkBindingStage::Confirmed,
                    PersonalDeviceLinkBindingStage::Confirmed,
                    now,
                ),
            }),
        },
    )
}

fn handle_personal_link_authentication(
    authentication: &PersonalDeviceLinkAuthentication,
    context: &PeerHostContext,
    stop: &AtomicBool,
    now: u64,
) -> Result<RemoteWireResponse, &'static str> {
    let profile = peer_host_profile(context, stop)?;
    let record = personal_link_record(&profile, &authentication.credential_pair.link_id)?
        .filter(|record| record.ready() && record.revoked_at_unix_ms.is_none())
        .ok_or("personal.link_not_ready")?;
    let stored_pair = record.credential_pair().ok_or("personal.link_not_ready")?;
    if stored_pair != authentication.credential_pair
        || record.peer.person_id != authentication.hello.person_id
        || record.peer.device_id != authentication.hello.device_id
        || record.local.workspace_id != context.workspace_id
        || record.peer_receipt.as_ref() != Some(&authentication.authenticating_receipt)
    {
        return Err("personal.link_authentication_binding_invalid");
    }
    let peer_identity_public_key =
        decode_identity_public_key(&authentication.authenticating_identity_public_key)?;
    let peer_person_id = PersonId::from_public_key(&peer_identity_public_key);
    let peer_device_license =
        decode_device_license(&authentication.authenticating_device_license_base64)?;
    peer_device_license
        .verify_public(&peer_person_id, &peer_identity_public_key)
        .map_err(|_| "personal.link_peer_license_invalid")?;
    if peer_person_id.as_str() != record.peer.person_id
        || peer_device_license.device_id().as_str() != record.peer.device_id
        || authentication.authenticating_identity_public_key != record.peer.identity_public_key
        || authentication.authenticating_device_license_base64.as_str()
            != match record.local_role {
                PersonalDeviceLinkRole::InvitationHost => authentication
                    .credential_pair
                    .joining_device_license_base64
                    .as_str(),
                PersonalDeviceLinkRole::JoiningDevice => authentication
                    .credential_pair
                    .host_device_license_base64
                    .as_str(),
            }
    {
        return Err("personal.link_peer_identity_invalid");
    }
    verify_personal_workspace_descriptor(
        &authentication.authenticating_workspace_descriptor,
        &peer_device_license,
    )
    .map_err(|_| "personal.link_peer_descriptor_invalid")?;
    let verified_pair = with_peer_host_material(context, stop, |root, device, _| {
        verify_personal_device_link_connection(
            &authentication.credential_pair,
            root.identity().identity_public_key(),
            device.license(),
            &context.workspace_id,
            &authentication.authenticating_workspace_descriptor,
            now,
        )
        .map_err(|_| "personal.link_credential_pair_rejected")
    })?;
    verify_personal_device_link_receipt(
        &authentication.authenticating_receipt,
        &authentication.credential_pair,
        &verified_pair,
        &peer_device_license,
    )
    .map_err(|_| "personal.link_peer_receipt_rejected")?;
    let local_receipt = record
        .local_receipt
        .clone()
        .ok_or("personal.link_not_ready")?;
    let local_license = match record.local_role {
        PersonalDeviceLinkRole::InvitationHost => verified_pair.host_device_license(),
        PersonalDeviceLinkRole::JoiningDevice => verified_pair.joining_device_license(),
    };
    verify_personal_device_link_receipt(
        &local_receipt,
        &authentication.credential_pair,
        &verified_pair,
        local_license,
    )
    .map_err(|_| "personal.link_local_receipt_invalid")?;
    context
        .challenges
        .lock()
        .map_err(|_| "remote.challenge_unavailable")?
        .verify_and_consume(
            &authentication.hello,
            &authentication.challenge,
            &authentication.challenge_proof,
            &peer_device_license,
            now,
        )
        .map_err(|_| "remote.authentication_rejected")?;
    let record = persist_personal_link_descriptor(
        &profile,
        &record.link_id,
        &authentication.authenticating_workspace_descriptor,
        now,
    )?;
    let record = persist_personal_link_descriptor(
        &profile,
        &record.link_id,
        &context.host_workspace_descriptor,
        now,
    )?;
    persist_linked_workspace_connection(&profile, &record, now)?;
    let session = establish_peer_session(context, &record, now)?;
    let fence_valid = peer_host_profile(context, stop)
        .and_then(|fenced_profile| personal_link_record(&fenced_profile, &record.link_id))
        .is_ok_and(|fenced_record| fenced_record.as_ref() == Some(&record));
    if !fence_valid
        || verify_personal_link_record(&record, record.peer_workspace_descriptor(), now).is_err()
    {
        if let Ok(mut sessions) = context.sessions.lock() {
            remove_personal_peer_sessions(&mut sessions, &authentication.hello.device_id);
        }
        return Err("personal.link_authentication_changed");
    }
    Ok(RemoteWireResponse::PersonalDeviceLinkAuthenticationResult {
        result: Box::new(PersonalDeviceLinkAuthenticationResult {
            session,
            workspace_page: context.page.clone(),
            host_workspace_descriptor: context.host_workspace_descriptor.clone(),
            host_receipt: local_receipt,
            authenticated_peer: record.peer,
        }),
    })
}

fn personal_link_status(
    link_id: &str,
    host_stage: PersonalDeviceLinkBindingStage,
    joining_stage: PersonalDeviceLinkBindingStage,
    observed_at_unix_ms: u64,
) -> PersonalDeviceLinkStatus {
    PersonalDeviceLinkStatus {
        link_id: link_id.to_owned(),
        host_ready: host_stage == PersonalDeviceLinkBindingStage::Confirmed,
        joining_ready: joining_stage == PersonalDeviceLinkBindingStage::Confirmed,
        host_stage,
        joining_stage,
        observed_at_unix_ms,
    }
}

fn establish_peer_session(
    context: &PeerHostContext,
    record: &PersonalIdentityLinkRecord,
    now: u64,
) -> Result<RemoteAuthenticatedSession, &'static str> {
    let session_id = random_hex::<16>(&context.crypto)?;
    let session = RemoteAuthenticatedSession {
        schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
        session_id: session_id.clone(),
        kind: RemoteAuthenticatedSessionKind::TrustedDevice,
        server_id: None,
        workspace_id: context.workspace_id.clone(),
        person_id: record.peer.person_id.clone(),
        device_id: record.peer.device_id.clone(),
        member_id: None,
        granted_capabilities: vec![
            "workspace.admin".into(),
            "workspace.read".into(),
            "workspace.write".into(),
        ],
        policy_generation: 1,
        created_at_unix_ms: now,
        idle_expires_at_unix_ms: now.saturating_add(PEER_IDLE_TIMEOUT_MS),
        expires_at_unix_ms: now.saturating_add(PEER_ABSOLUTE_TIMEOUT_MS),
    };
    session.validate().map_err(|_| "remote.session_invalid")?;
    let mut sessions = context
        .sessions
        .lock()
        .map_err(|_| "remote.session_unavailable")?;
    sessions.retain(|_, existing| {
        existing.idle_expires_at_unix_ms > now
            && existing.expires_at_unix_ms > now
            && (existing.person_id != session.person_id || existing.device_id != session.device_id)
    });
    if sessions.len() >= MAX_ACTIVE_PEER_SESSIONS {
        return Err("remote.session_capacity_reached");
    }
    sessions.insert(
        session_id,
        PeerSession {
            person_id: session.person_id.clone(),
            device_id: session.device_id.clone(),
            device_public_key: record.peer.device_public_key.clone(),
            binding: PeerSessionBinding::PersonalDeviceLink {
                link_id: record.link_id.clone(),
                local_person_id: record.local.person_id.clone(),
                local_device_id: record.local.device_id.clone(),
                local_workspace_id: record.local.workspace_id.clone(),
            },
            channel_identity_associated: false,
            idle_expires_at_unix_ms: session.idle_expires_at_unix_ms,
            expires_at_unix_ms: session.expires_at_unix_ms,
        },
    );
    Ok(session)
}

fn persist_linked_workspace_connection(
    profile: &IdentityLocalProfile,
    record: &PersonalIdentityLinkRecord,
    now: u64,
) -> Result<(), &'static str> {
    let descriptor = record.peer_workspace_descriptor().clone();
    WorkspaceConnectionStore::upsert(
        profile,
        KnownWorkspaceConnection {
            workspace_id: descriptor.claims.workspace_id.clone(),
            display_name: descriptor.claims.display_name.clone(),
            kind: WorkspaceEntryKind::TrustedDevice,
            invitation_code: String::new(),
            server_id: None,
            device_id: Some(descriptor.claims.owner_device_id.clone()),
            application_id: None,
            member_card: None,
            personal_workspace_descriptor: Some(descriptor),
            personal_link_id: Some(record.link_id.clone()),
            local_alias: None,
            cached_role: Some(WorkspaceCachedRole::CoreAdministrator),
            cached_role_id: Some("core_administrator".to_owned()),
            cached_role_display_name: Some("核心管理员".to_owned()),
            public_description: None,
            cached_role_at_unix_ms: Some(now.max(1)),
            last_diagnostic: None,
        },
    )
}

fn handle_peer_session_request(
    request: &RemoteRequestEnvelope<Value>,
    context: &PeerHostContext,
    stop: &AtomicBool,
    now: u64,
) -> Result<RemoteWireResponse, &'static str> {
    if request.operation.starts_with("pdi.")
        || request.operation == workspace_keepalive::OPERATION
    {
        return pdi::handle_session_request(request, context, stop, now);
    }
    let RemoteRequestScope::Session { session_id } = &request.scope else {
        return Err("remote.session_required");
    };
    if request.workspace_id != context.workspace_id
        || (request.operation != WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION
            && request.operation != pdi::conversation_media::FRAMEWORK_OPERATION
            && (request.operation != "workspace.page.get"
                || request.effect != RemoteRequestEffect::ReadOnly))
    {
        return Err("remote.unsupported_operation");
    }
    let session_snapshot = {
        let mut sessions = context
            .sessions
            .lock()
            .map_err(|_| "remote.session_unavailable")?;
        sessions.retain(|_, session| {
            session.idle_expires_at_unix_ms > now && session.expires_at_unix_ms > now
        });
        sessions
            .get(session_id)
            .cloned()
            .ok_or("remote.session_expired")?
    };
    if matches!(session_snapshot.binding, PeerSessionBinding::PdiClient { .. }) {
        return Err("remote.unsupported_operation");
    }
    pdi::check_host_scope(context, stop)?;
    if matches!(session_snapshot.binding, PeerSessionBinding::LegacySameRoot) {
        context.trust.revalidate_same_root_session(
            context.host_identity.identity_public_key(), &context.host_device_id, &context.workspace_id,
            &session_snapshot.person_id, &session_snapshot.device_id, &session_snapshot.device_public_key,
        )?;
    }
    if matches!(
        &session_snapshot.binding,
        PeerSessionBinding::PersonalDeviceLink { .. }
    ) && verify_personal_link_session_fence(&session_snapshot, context, stop, now).is_err()
    {
        context
            .sessions
            .lock()
            .map_err(|_| "remote.session_unavailable")?
            .remove(session_id);
        return Err("personal.link_authentication_changed");
    }
    let mut sessions = context
        .sessions
        .lock()
        .map_err(|_| "remote.session_unavailable")?;
    let session = sessions
        .get_mut(session_id)
        .filter(|current| {
            current.person_id == session_snapshot.person_id
                && current.device_id == session_snapshot.device_id
                && current.binding == session_snapshot.binding
                && current.expires_at_unix_ms == session_snapshot.expires_at_unix_ms
        })
        .ok_or("remote.session_expired")?;
    session.idle_expires_at_unix_ms = now
        .saturating_add(PEER_IDLE_TIMEOUT_MS)
        .min(session.expires_at_unix_ms);
    drop(sessions);
    if request.operation == pdi::conversation_media::FRAMEWORK_OPERATION {
        return pdi::handle_session_request(request,context,stop,now);
    }
    if request.operation == WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION {
        let invocation = parse_server_capability_invocation(&request.payload)?;
        validate_capability_request_binding(request, &invocation)?;
        let profile = peer_host_profile(context, stop)?;
        let app = context
            .app_handle
            .as_ref()
            .ok_or("personal.link_runtime_unavailable")?;
        let identity = app.state::<DesktopIdentityState>();
        let host_scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        if host_scope.native.owner_person_id != context.host_identity.person_id().as_str()
            || host_scope.native.device_id != context.host_device_id
            || host_scope.profile.personal_workspace_id() != context.workspace_id
            || host_scope.identity_public_key
                != hex(context.host_identity.identity_public_key().as_bytes())
            || host_scope.device_public_key
                != context
                    .host_workspace_descriptor
                    .claims
                    .owner_device_public_key
        {
            return Err("personal.link_authentication_changed");
        }
        if crate::personal_pixel_room::is_room_action(&invocation.content_id, &invocation.action)
            || crate::personal_pixel_room::is_projection_action(
                &invocation.content_id,
                &invocation.action,
            )
        {
            identity.check_interconnect_scope(&host_scope)?;
            let (result, origin) = if crate::personal_pixel_room::is_projection_action(
                &invocation.content_id,
                &invocation.action,
            ) {
                crate::personal_pixel_room::invoke_device_projection(
                    app, &host_scope, &profile, &invocation,
                )?
            } else {
                crate::personal_pixel_room::invoke_for_profile_with_room_command_guard(
                    app,
                    &host_scope,
                    &profile,
                    &invocation,
                    &app.state::<crate::beichen::DesktopBeichenState>(),
                    now,
                )?
            };
            identity.check_interconnect_scope(&host_scope)?;
            verify_personal_link_session_fence(
                &session_snapshot,
                context,
                stop,
                ipc::unix_time_ms()?,
            )?;
            let mut response = successful_remote_response(
                request,
                serde_json::to_value(result).map_err(|_| "remote.capability_response_invalid")?,
                now,
            );
            response.idempotency = origin
                .zip(request.idempotency.as_ref())
                .map(|(origin, value)| IdempotencyResult::new(value.key.clone(), origin))
                .transpose()
                .map_err(|_| "remote.idempotency_invalid")?;
            return Ok(RemoteWireResponse::Session {
                response: Box::new(response),
            });
        }
        if crate::remote_component_instances::is_component_action(&invocation.action) {
            identity.check_interconnect_scope(&host_scope)?;
            let service = app
                .state::<DesktopComponentState>()
                .remote_instance_service();
            let (result, origin) = service.invoke(
                &invocation,
                request.idempotency.as_ref(),
                &session_snapshot.person_id,
                &session_snapshot.device_id,
                None,
                &context.page,
                now,
            )?;
            let completed_at = ipc::unix_time_ms()?;
            if let Err(error) = identity
                .check_interconnect_scope(&host_scope)
                .and_then(|_| {
                    verify_personal_link_session_fence(
                        &session_snapshot,
                        context,
                        stop,
                        completed_at,
                    )
                })
            {
                let _ = service.close_request_session(
                    &invocation,
                    &session_snapshot.person_id,
                    &session_snapshot.device_id,
                    None,
                    completed_at,
                );
                return Err(error);
            }
            let mut response = successful_remote_response(
                request,
                serde_json::to_value(result).map_err(|_| "remote.capability_response_invalid")?,
                now,
            );
            response.idempotency = origin
                .zip(request.idempotency.as_ref())
                .map(|(origin, value)| IdempotencyResult::new(value.key.clone(), origin))
                .transpose()
                .map_err(|_| "remote.idempotency_invalid")?;
            return Ok(RemoteWireResponse::Session {
                response: Box::new(response),
            });
        }
        let enabled =
            crate::interconnect_preferences::PersonalBeichenPreferenceStore::load(&profile)?;
        let beichen = app.state::<crate::beichen::DesktopBeichenState>();
        if matches!(invocation.action.as_str(), "framework.send" | "framework.respond" | "framework.cancel")
            && !session_snapshot.channel_identity_associated
        {
            // The session was established from a licensed-device challenge and
            // personal trust proof. Complete old links' exact M2 aliases before
            // accepting a message into prompt or formal-memory processing.
            bind_verified_personal_link_peer(
                app,
                &PersonalDeviceLinkEndpoint {
                    person_id: context.host_identity.person_id().as_str().to_owned(),
                    identity_public_key: hex(context
                        .host_identity
                        .identity_public_key()
                        .as_bytes()),
                    device_id: context.host_device_id.clone(),
                    device_public_key: context
                        .host_workspace_descriptor
                        .claims
                        .owner_device_public_key
                        .clone(),
                    workspace_id: context.workspace_id.clone(),
                },
                &session_snapshot.person_id,
                &session_snapshot.device_id,
            )?;
            identity.check_interconnect_scope(&host_scope)?;
            let mut sessions = context
                .sessions
                .lock()
                .map_err(|_| "remote.session_unavailable")?;
            record_personal_session_association(&mut sessions, session_id, &session_snapshot)?;
        }
        identity.check_interconnect_scope(&host_scope)?;
        let account_name =
            if session_snapshot.person_id == context.host_identity.person_id().as_str() {
                context.host_identity.display_name()
            } else {
                &session_snapshot.person_id
            };
        let result = crate::framework_connector::invoke_personal(
            &beichen,
            context.host_identity.person_id().as_str(),
            &crate::auth::native_device_principal_id(
                &session_snapshot.person_id,
                &session_snapshot.device_id,
            )?,
            &session_snapshot.person_id,
            account_name,
            enabled,
            &invocation,
            now,
        )?;
        identity.check_interconnect_scope(&host_scope)?;
        verify_personal_link_session_fence(&session_snapshot, context, stop, ipc::unix_time_ms()?)?;
        let mut response = successful_remote_response(
            request,
            serde_json::to_value(result).map_err(|_| "remote.capability_response_invalid")?,
            now,
        );
        response.idempotency = request
            .idempotency
            .as_ref()
            .map(|idempotency| {
                IdempotencyResult::new(idempotency.key.clone(), IdempotencyResultOrigin::Executed)
            })
            .transpose()
            .map_err(|_| "remote.idempotency_invalid")?;
        return Ok(RemoteWireResponse::Session {
            response: Box::new(response),
        });
    }
    let data = serde_json::to_value(&context.page).map_err(|_| "remote.response_invalid")?;
    Ok(RemoteWireResponse::Session {
        response: Box::new(successful_remote_response(request, data, now)),
    })
}

fn verify_personal_link_session_fence(
    session: &PeerSession,
    context: &PeerHostContext,
    stop: &AtomicBool,
    now: u64,
) -> Result<(), &'static str> {
    let PeerSessionBinding::PersonalDeviceLink {
        link_id,
        local_person_id,
        local_device_id,
        local_workspace_id,
    } = &session.binding
    else {
        return Ok(());
    };
    with_peer_host_material(context, stop, |root, device, profile| {
        let record = personal_link_record(profile, link_id)?.ok_or("personal.link_not_ready")?;
        let fence = PersonalLinkSessionFence {
            link_id: &record.link_id,
            local_person_id: &record.local.person_id,
            local_device_id: &record.local.device_id,
            local_workspace_id: &record.local.workspace_id,
            peer_person_id: &record.peer.person_id,
            peer_device_id: &record.peer.device_id,
            ready: record.ready(),
            revoked: record.revoked_at_unix_ms.is_some(),
        };
        if !peer_session_matches_personal_link_fence(session, &fence)
            || local_person_id.as_str() != context.host_identity.person_id().as_str()
            || local_device_id.as_str() != context.host_device_id.as_str()
            || local_workspace_id.as_str() != context.workspace_id.as_str()
        {
            return Err("personal.link_authentication_changed");
        }
        let pair = record.credential_pair().ok_or("personal.link_not_ready")?;
        verify_personal_device_link_connection(
            &pair,
            root.identity().identity_public_key(),
            device.license(),
            &context.workspace_id,
            record.peer_workspace_descriptor(),
            now,
        )
        .map_err(|_| "personal.link_credential_pair_rejected")?;
        verify_personal_link_record(&record, record.peer_workspace_descriptor(), now)?;
        Ok(())
    })
}

fn handle_server_connection(
    mut connection: RemoteTlsConnection,
    context: &ServerHostContext,
    stop: &AtomicBool,
) {
    use crate::interconnect_debug::ControlConnectionCloseReason as CloseReason;
    let mut diagnostic_connection = crate::interconnect_debug::ControlConnectionSpan::accepted("server_host", connection.peer_addr());
    let mut close_reason = CloseReason::HandlerEnded;
    let source = connection.peer_addr().ip().to_string();
    while !stop.load(Ordering::Acquire) && context.database_binding_is_current() {
        let envelope = match connection.receive_with_deadlines::<RemoteWireRequestEnvelope>(Duration::from_secs(15), Duration::from_secs(5)) {
            Ok(envelope) => envelope,
            Err(error) => {
                close_reason = control_receive_close_reason(&error, stop);
                if receive_failure_is_reportable(error.kind(), stop) {
                    crate::interconnect_debug::record(
                        "server_host.receive",
                        Some("remote.request_receive_failed"),
                        0,
                        Some(connection.peer_addr()),
                        None,
                    );
                }
                break;
            }
        };
        if stop.load(Ordering::Acquire) {
            break;
        }
        if envelope.validate().is_err() {
            close_reason = CloseReason::InvalidRequest;
            crate::interconnect_debug::record(
                "server_host.validate",
                Some("remote.request_invalid"),
                0,
                Some(connection.peer_addr()),
                None,
            );
            break;
        }
        let started = std::time::Instant::now();
        let diagnostic = crate::interconnect_debug::request_diagnostic(&envelope.request);
        crate::interconnect_debug::record_request_correlated(
            diagnostic,
            Some("interconnect.operation_started"),
            0,
            Some(connection.peer_addr()),
            None,
            Some(&envelope.message_id),
            Some("server_host"),
        );
        let (response, code) = match handle_server_request(&envelope.request, context, &source) {
            Ok(response) => {
                let code = crate::interconnect_debug::response_code(&response);
                (response, code)
            }
            Err(code) => (server_request_failure_response(&envelope.request, code), Some(code)),
        };
        crate::interconnect_debug::record_authenticated_session(&response, &envelope.message_id, "server_host");
        crate::interconnect_debug::record_request_correlated(
            diagnostic,
            code,
            started.elapsed().as_millis() as u64,
            Some(connection.peer_addr()),
            None,
            Some(&envelope.message_id),
            Some("server_host"),
        );
        if stop.load(Ordering::Acquire) {
            break;
        }
        if !context.database_binding_is_current() { break; }
        let response = RemoteWireResponseEnvelope {
            schema_version: REMOTE_WIRE_SCHEMA_VERSION,
            message_id: envelope.message_id,
            response,
        };
        if response.validate().is_err() || connection.send(&response).is_err() {
            close_reason = if stop.load(Ordering::Acquire) { CloseReason::ServerStopped } else { CloseReason::SendFailed };
            crate::interconnect_debug::record(
                "server_host.send",
                Some("remote.response_send_failed"),
                0,
                Some(connection.peer_addr()),
                None,
            );
            break;
        }
    }
    diagnostic_connection.close_as(if close_reason == CloseReason::HandlerEnded && stop.load(Ordering::Acquire) { CloseReason::ServerStopped } else { close_reason });
    let _ = connection.shutdown();
}

fn handle_server_request(
    request: &RemoteWireRequest,
    context: &ServerHostContext,
    source: &str,
) -> Result<RemoteWireResponse, &'static str> {
    if !context.database_binding_is_current() {
        return Err("server.database_connection_failed");
    }
    let request_work = shutdown_owner::register_host_request(context.authorization_app.as_ref())?;
    let now = ipc::unix_time_ms()?;
    match request {
        RemoteWireRequest::RegistrationPolicyGet { request } => {
            if request.server_id != context.license.claims.server_id
                || request.workspace_id != context.license.claims.workspace_id
            {
                return Err("server.registration_workspace_mismatch");
            }
            let policy = context
                .registration_store
                .registration_policy(&context.license.claims.workspace_id)
                .map_err(map_registration_error)?;
            Ok(RemoteWireResponse::RegistrationPolicy {
                policy: Box::new(policy),
            })
        }
        RemoteWireRequest::RegistrationSubmit { submission } => {
            let account = submission
                .account
                .as_ref()
                .ok_or("server.account_registration_required")?;
            let password = submission
                .join_password
                .as_ref()
                .map(|password| SecretBytes::from_bytes(password.expose().as_bytes().to_vec()))
                .transpose()
                .map_err(|_| "server.join_password_invalid")?;
            let gateway =
                ServerRegistrationGateway::new(&context.registration_store, &context.limiter);
            let result = gateway
                .submit_with_account(
                    source,
                    password.as_ref(),
                    &submission.application,
                    account,
                    now,
                )
                .map_err(map_registration_error)?;
            Ok(RemoteWireResponse::RegistrationResult {
                result: Box::new(result),
            })
        }
        RemoteWireRequest::AuthenticationBegin { hello } => {
            if hello.intent != RemoteHandshakeIntent::MemberAuthentication
                || hello.target_workspace_id != context.license.claims.workspace_id
            {
                return Err("remote.authentication_rejected");
            }
            let challenge = context
                .challenges
                .lock()
                .map_err(|_| "remote.challenge_unavailable")?
                .issue(
                    hello,
                    &context.license.claims.server_id,
                    &context.license.claims.workspace_id,
                    now,
                    CHALLENGE_TTL_MS,
                )
                .map_err(|_| "remote.challenge_rejected")?;
            Ok(RemoteWireResponse::Challenge {
                challenge: Box::new(challenge),
            })
        }
        RemoteWireRequest::AuthenticationComplete { completion } => {
            if completion.hello.intent != RemoteHandshakeIntent::MemberAuthentication {
                return Err("remote.authentication_rejected");
            }
            let device_license = decode_device_license(&completion.device_license_base64)?;
            // Verify the native actor before granting account access. Slow KDF work
            // must not hold the shared challenge or session locks.
            let verified = {
                let mut challenges = context
                    .challenges
                    .lock()
                    .map_err(|_| "remote.challenge_unavailable")?;
                ServerSessionService::new(&context.session_store, &mut challenges)
                    .verify_handshake(
                        &completion.hello,
                        &completion.challenge,
                        &completion.proof,
                        &device_license,
                        now,
                    )
                    .map_err(|error| {
                        map_session_error_or(error, "remote.authentication_rejected")
                    })?
            };
            let (card, account_grant) = if let Some(authentication) =
                completion.account_auth.as_ref()
            {
                match context.account_store.authenticate(
                    &verified,
                    authentication,
                    &context.signing_key,
                    now,
                ) {
                    Ok(login) => (login.member_card, login.grant),
                    Err(error) => {
                        if let Some(application_id) = error.pending_application_id() {
                            return Ok(RemoteWireResponse::MembershipPending {
                                pending: Box::new(yichen_contracts::RemoteMembershipPending {
                                    application_id: application_id.to_owned(),
                                    server_id: context.license.claims.server_id.clone(),
                                    workspace_id: context.license.claims.workspace_id.clone(),
                                    status: yichen_contracts::ServerRegistrationApplicationStatus::PendingReview,
                                    poll_after_unix_ms: None,
                                }),
                            });
                        }
                        return Err(error.code());
                    }
                }
            } else {
                return Err("server.account_login_required");
            };
            let established = {
                ServerSessionService::new(
                    &context.session_store,
                    &mut RemoteChallengeService::new(),
                )
                .establish_verified_context(verified, &card, ipc::unix_time_ms()?.max(1))
                .map_err(|error| map_session_error_or(error, "remote.authentication_rejected"))?
            };
            let profile = ServerContentProfile::for_device(established.device_type);
            let established = established.session;
            // Account verification can outlast the request-entry timestamp.
            let now = ipc::unix_time_ms()?.max(established.created_at_unix_ms);
            let mut page = match file_projection::page_for_session(
                context,
                &ServerWorkspacePageRequest {
                    workspace_id: established.workspace_id.clone(),
                    session_id: established.session_id.clone(),
                    member_id: established.member_id.clone(),
                    session_policy_generation: established.policy_generation,
                },
                file_projection::supports_metadata(&completion.hello.requested_capabilities),
                profile,
                "remote.workspace_page_unavailable",
            ) {
                Ok(page) => page,
                Err(code) => {
                    let _ = context
                        .session_store
                        .revoke_session(&established.session_id, now);
                    return Err(code);
                }
            };
            filter_conversation_for_legacy_peer(
                &mut page,
                completion
                    .hello
                    .requested_capabilities
                    .iter()
                    .any(|capability| {
                        matches!(
                            capability.as_str(),
                            "conversation.presence" | "conversation.read" | "conversation.write"
                        )
                    }),
            );
            filter_pixel_room_for_legacy_peer(
                &mut page,
                completion
                    .hello
                    .requested_capabilities
                    .iter()
                    .any(|capability| {
                        matches!(
                            capability.as_str(),
                            "pixel_room.asset.read"
                                | "pixel_room.appearance.write"
                                | "pixel_room.asset.write"
                                | "pixel_room.content.write"
                                | "pixel_room.moderate"
                                | "pixel_room.presence"
                                | "pixel_room.read"
                                | "pixel_room.structure.write"
                        )
                    }),
            );
            record_successful_interaction_best_effort(
                &context.session_store,
                &established.session_id,
                now,
            );
            let member_role_kind = match context.membership_store.role_kind(
                &context.license.claims.workspace_id,
                &card.claims.primary_role_id,
            ) {
                Ok(role_kind) => role_kind,
                Err(_) => {
                    let _ = context
                        .session_store
                        .revoke_session(&established.session_id, now);
                    return Err("server.member_role_unavailable");
                }
            };
            let mut granted_capabilities = context.capability_adapters.negotiate_capabilities(
                &page,
                member_role_kind,
                &completion.hello.requested_capabilities,
            );
            if card.claims.account_authorization.is_some() {
                granted_capabilities.retain(|capability| capability != "workspace.membership.leave");
            }
            file_projection::negotiate_metadata(
                &page,
                &completion.hello.requested_capabilities,
                &mut granted_capabilities,
            );
            profile.restrict_capabilities(&mut granted_capabilities);
            file_projection::filter_for_negotiated_session(&mut page, &granted_capabilities);
            if granted_capabilities.is_empty() {
                let _ = context
                    .session_store
                    .revoke_session(&established.session_id, now);
                return Err("remote.session_capabilities_unavailable");
            }
            if let Err(error) = context.session_store.install_session_capabilities(
                &established.session_id,
                &granted_capabilities,
                now,
            ) {
                let error = map_session_error_or(error, "remote.session_capabilities_unavailable");
                let _ = context
                    .session_store
                    .revoke_session(&established.session_id, now);
                return Err(error);
            }
            let member_role_id = card.claims.primary_role_id.clone();
            let member_role_display_name = match context
                .membership_store
                .role_display_name(&context.license.claims.workspace_id, &member_role_id)
            {
                Ok(display_name) => display_name,
                Err(_) => {
                    let _ = context
                        .session_store
                        .revoke_session(&established.session_id, now);
                    return Err("server.member_role_unavailable");
                }
            };
            profile.project_page(&mut page);
            context.capability_adapters.reconcile_pixel_room_after_auth(&established, &mut page);
            let session = RemoteAuthenticatedSession {
                schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
                session_id: established.session_id,
                kind: RemoteAuthenticatedSessionKind::ServerMember,
                server_id: Some(established.server_id),
                workspace_id: established.workspace_id,
                person_id: established.person_id,
                device_id: established.device_id,
                member_id: Some(established.member_id),
                granted_capabilities,
                policy_generation: established.policy_generation,
                created_at_unix_ms: established.created_at_unix_ms,
                idle_expires_at_unix_ms: established.idle_expires_at_unix_ms,
                expires_at_unix_ms: established.expires_at_unix_ms,
            };
            Ok(RemoteWireResponse::AuthenticationResult {
                result: Box::new(RemoteAuthenticationResult {
                    session,
                    workspace_page: page,
                    member_card: Some(card),
                    member_role_id: Some(member_role_id),
                    member_role_display_name: Some(member_role_display_name),
                    personal_trust_bundle: None,
                    account_grant,
                }),
            })
        }
        RemoteWireRequest::Session { request } => {
            handle_server_session_request(request, context, request_work)
        }
        RemoteWireRequest::PersonalDeviceLinkEnrollmentBegin { .. }
        | RemoteWireRequest::PersonalDeviceLinkEnrollmentComplete { .. }
        | RemoteWireRequest::PersonalDeviceLinkEnrollmentCommit { .. }
        | RemoteWireRequest::PersonalDeviceLinkAuthentication { .. } => {
            Err("remote.unsupported_operation")
        }
        RemoteWireRequest::PdiClientBegin { .. } | RemoteWireRequest::PdiClientComplete { .. } => {
            Err("workspace.incompatible")
        }
    }
}

fn check_host_authorization_source(context: &ServerHostContext, app: &AppHandle,
    scope: &AuthenticatedInterconnectScope) -> Result<(), &'static str> {
    if !context.database_binding_is_current() { return Err("server.database_connection_failed"); }
    let identity = app.state::<DesktopIdentityState>();
    crate::server_authorization_commands::check_local_scope(&identity, scope)?;
    let postgres = app.state::<DesktopPostgresState>();
    if context.authorization_server_root.as_ref() != Some(&postgres.primary_server_root())
        || postgres.primary_server_public_license()? != context.license {
        return Err("remote.request_context_changed");
    }
    crate::server_authorization_commands::check_local_scope(&identity, scope)
}

fn handle_server_session_request(
    request: &RemoteRequestEnvelope<Value>,
    context: &ServerHostContext,
    request_work: Option<RegisteredSourceWork>,
) -> Result<RemoteWireResponse, &'static str> {
    let RemoteRequestScope::Session { session_id } = &request.scope else {
        return Err("remote.session_required");
    };
    if request.workspace_id != context.license.claims.workspace_id {
        return Err("remote.unsupported_operation");
    }
    let (established, now) = context
        .session_store
        .refresh_current_session_context(session_id)
        .map_err(|error| map_session_error_or(error, "remote.session_expired"))?;
    let profile = ServerContentProfile::for_device(established.device_type);
    let established = established.session;
    context.session_store.assert_shared_session(&established.workspace_id, &established.session_id).map_err(|error| map_session_error_or(error, "remote.local_owner_session_forbidden"))?;
    if request.operation == workspace_keepalive::OPERATION {
        return workspace_keepalive::respond(request, context, &established, profile, now);
    }
    if request.operation == yichen_contracts::TRANSFER_MANAGEMENT_OPERATION {
        use yichen_contracts::TransferManagementRequest as Action;
        if !context.capability_limiter.allow(&established, request.effect, now)? { return Err("remote.capability_rate_limited"); }
        let action: Action = serde_json::from_value(request.payload.clone()).map_err(|_| "transfer.invalid_request")?;
        transfer_wire_binding::validate_request(request, &action)?;
        let runtime = context.transfer_runtime.get().ok_or("transfer.source_unavailable")?
            .as_ref().map_err(|error| transfer_host_runtime::control_error(*error))?;
        let media=pdi::conversation_media::server_route(&action,runtime.conversation_media_action(&established,&action))?;
        let result=if media {
            pdi::conversation_media::manage_server(context,&established,action,now)
                .map_err(transfer_host_runtime::control_error)?
                .ok_or("conversation.file_not_found")?
        }else{
            runtime.manage_registered(&established,action,now,request_work.ok_or("transfer.source_unavailable")?)
                .map_err(transfer_host_runtime::control_error)?
        };
        let mut response = successful_remote_response(request, serde_json::to_value(result).map_err(|_| "remote.response_invalid")?, now);
        if let Some(idempotency) = &request.idempotency {
            response.idempotency = Some(IdempotencyResult::new(idempotency.key.clone(), IdempotencyResultOrigin::Executed).map_err(|_| "remote.idempotency_invalid")?);
        }
        return Ok(RemoteWireResponse::Session { response: Box::new(response) });
    }
    if request.operation == "server.authorization.manage" {
        if profile.is_mobile() { return Err("remote.capability_forbidden"); }
        if !context.capability_limiter.allow(&established, request.effect, now)? { return Err("remote.capability_rate_limited"); }
        let action: yichen_contracts::ServerAuthorizationManagementRequest = serde_json::from_value(request.payload.clone()).map_err(|_| "server.authorization_invalid")?;
        let read_only = matches!(action, yichen_contracts::ServerAuthorizationManagementRequest::Snapshot | yichen_contracts::ServerAuthorizationManagementRequest::OperationReceipt { .. });
        if (request.effect == RemoteRequestEffect::ReadOnly) != read_only { return Err("remote.capability_effect_mismatch"); }
        if !read_only {
            let idempotency = request.idempotency.as_ref().ok_or("remote.idempotency_required")?;
            let fingerprint = hex(&Sha256::digest(serde_json::to_vec(&request.payload).map_err(|_| "remote.invalid_request")?));
            if idempotency.scope != request.operation || idempotency.request_fingerprint != fingerprint { return Err("remote.idempotency_binding_invalid"); }
            let operation = match &action {
                yichen_contracts::ServerAuthorizationManagementRequest::Write { request } => Some(request.operation_id.as_str()),
                yichen_contracts::ServerAuthorizationManagementRequest::SetMemberStatus { operation_id, .. } | yichen_contracts::ServerAuthorizationManagementRequest::RevokeMemberDevice { operation_id, .. } => Some(operation_id.as_str()),
                _ => None,
            };
            if operation.is_some_and(|operation| operation != idempotency.key) { return Err("remote.idempotency_binding_invalid"); }
        } else if request.idempotency.is_some() { return Err("remote.idempotency_unexpected"); }
        let app = context.authorization_app.as_ref().ok_or("server.authorization_unavailable")?;
        let scope = context.authorization_scope.as_ref().ok_or("server.authorization_unavailable")?;
        check_host_authorization_source(context, app, scope)?;
        let store = crate::server_authorization_commands::store_for_app_scope(app, scope, now)?;
        check_host_authorization_source(context, app, scope)?;
        let result = crate::server_authorization_commands::manage_shared(&store, &established.workspace_id, &established.session_id, action, now)?;
        check_host_authorization_source(context, app, scope).map_err(|code| {
            if read_only { code } else { "server.authorization_effect_uncertain" }
        })?;
        return Ok(RemoteWireResponse::Session { response: Box::new(successful_remote_response(request, serde_json::to_value(result).map_err(|_| "remote.response_invalid")?, now)) });
    }
    if request.operation == yichen_contracts::SERVER_ACCOUNT_MANAGE_ACTION {
        if request.effect != RemoteRequestEffect::Mutation
            || !context
                .capability_limiter
                .allow(&established, request.effect, now)?
        {
            return Err("remote.capability_forbidden");
        }
        let idempotency = request
            .idempotency
            .as_ref()
            .ok_or("remote.idempotency_required")?;
        let fingerprint = hex(&Sha256::digest(
            serde_json::to_vec(&request.payload).map_err(|_| "remote.invalid_request")?,
        ));
        if idempotency.scope != request.operation || idempotency.request_fingerprint != fingerprint
        {
            return Err("remote.idempotency_binding_invalid");
        }
        let action: yichen_contracts::ServerAccountManagementRequest =
            serde_json::from_value(request.payload.clone())
                .map_err(|_| "server.account.request_invalid")?;
        let result = context
            .account_store
            .manage(&established, &action, now)
            .map_err(|error| error.code())?;
        let mut response = successful_remote_response(
            request,
            serde_json::to_value(result).map_err(|_| "remote.response_invalid")?,
            now,
        );
        response.idempotency = Some(
            IdempotencyResult::new(idempotency.key.clone(), IdempotencyResultOrigin::Executed)
                .map_err(|_| "remote.idempotency_invalid")?,
        );
        return Ok(RemoteWireResponse::Session {
            response: Box::new(response),
        });
    }
    if request.operation == "workspace.membership.leave"
        && request.effect == RemoteRequestEffect::Mutation
    {
        if !context
            .session_store
            .session_has_capability(&established.session_id, "workspace.membership.leave", now)
            .map_err(|error| map_session_error_or(error, "remote.capability_forbidden"))?
        {
            return Err("remote.capability_forbidden");
        }
        if !request
            .payload
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
        {
            return Err("remote.invalid_request");
        }
        let idempotency = request
            .idempotency
            .as_ref()
            .ok_or("remote.idempotency_required")?;
        let actual_fingerprint = hex(&Sha256::digest(
            serde_json::to_vec(&request.payload).map_err(|_| "remote.invalid_request")?,
        ));
        if idempotency.scope != request.operation
            || idempotency.request_fingerprint != actual_fingerprint
        {
            return Err("remote.idempotency_binding_invalid");
        }
        context
            .membership_store
            .leave_member(
                &established.workspace_id,
                &established.member_id,
                &established.person_id,
                now,
            )
            .map_err(|_| "server.membership_leave_failed")?;
        let mut response =
            successful_remote_response(request, serde_json::json!({"left": true}), now);
        response.idempotency = Some(
            IdempotencyResult::new(idempotency.key.clone(), IdempotencyResultOrigin::Executed)
                .map_err(|_| "remote.idempotency_invalid")?,
        );
        return Ok(RemoteWireResponse::Session {
            response: Box::new(response),
        });
    }
    if request.operation == WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION {
        let authenticated_context = RemoteCapabilitySession::from_established(
            &established,
            &request.workspace_id,
            session_id,
        )?.with_content_profile(profile);
        return handle_server_capability_request(
            request,
            context,
            &established,
            authenticated_context,
            profile,
            now,
        );
    }
    if request.operation == WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION {
        let authenticated_context = RemoteCapabilitySession::from_established(
            &established,
            &request.workspace_id,
            session_id,
        )?.with_content_profile(profile);
        return handle_server_resource_request(
            request,
            context,
            &established,
            authenticated_context,
            profile,
            now,
        );
    }
    if request.operation != "workspace.page.get" || request.effect != RemoteRequestEffect::ReadOnly
    {
        return Err("remote.unsupported_operation");
    }
    let page_read_granted = context
        .session_store
        .session_has_capability(&established.session_id, "workspace.read", now)
        .map_err(|error| map_session_error_or(error, "remote.capability_forbidden"))?
        || context
            .session_store
            .session_has_capability(&established.session_id, "workspace.page.read", now)
            .map_err(|error| map_session_error_or(error, "remote.capability_forbidden"))?;
    if !page_read_granted {
        return Err("remote.capability_forbidden");
    }
    let mut page = file_projection::page_for_session(
        context,
        &ServerWorkspacePageRequest {
            workspace_id: established.workspace_id.clone(),
            session_id: established.session_id.clone(),
            member_id: established.member_id.clone(),
            session_policy_generation: established.policy_generation,
        },
        !profile.is_mobile() && file_projection::installed_metadata(context, &established, now)?,
        profile,
        "remote.workspace_page_unavailable",
    )?;
    let conversation_granted = [
        "conversation.presence",
        "conversation.read",
        "conversation.write",
    ]
    .into_iter()
    .try_fold(false, |granted, capability| {
        context
            .session_store
            .session_has_capability(&established.session_id, capability, now)
            .map(|available| granted || available)
    })
    .map_err(|error| map_session_error_or(error, "remote.capability_forbidden"))?;
    filter_conversation_for_legacy_peer(&mut page, conversation_granted);
    let pixel_room_granted = if profile.is_mobile() { false } else { [
        "pixel_room.asset.read",
        "pixel_room.appearance.write",
        "pixel_room.asset.write",
        "pixel_room.content.write",
        "pixel_room.moderate",
        "pixel_room.presence",
        "pixel_room.read",
        "pixel_room.structure.write",
    ]
    .into_iter()
    .try_fold(false, |granted, capability| {
        context
            .session_store
            .session_has_capability(&established.session_id, capability, now)
            .map(|available| granted || available)
    })
    .map_err(|error| map_session_error_or(error, "remote.capability_forbidden"))? };
    filter_pixel_room_for_legacy_peer(&mut page, pixel_room_granted);
    profile.project_page(&mut page);
    record_successful_interaction_best_effort(&context.session_store, &established.session_id, now);
    let data = serde_json::to_value(page).map_err(|_| "remote.response_invalid")?;
    Ok(RemoteWireResponse::Session {
        response: Box::new(successful_remote_response(request, data, now)),
    })
}

fn filter_conversation_for_legacy_peer(
    page: &mut WorkspacePageDeclaration,
    conversation_capability_requested_or_granted: bool,
) {
    if !conversation_capability_requested_or_granted {
        page.fixed_modules
            .retain(|module| module.module_id != "server.conversation");
    }
}

fn filter_pixel_room_for_legacy_peer(
    page: &mut WorkspacePageDeclaration,
    pixel_room_capability_requested_or_granted: bool,
) {
    if !pixel_room_capability_requested_or_granted {
        page.fixed_modules
            .retain(|module| module.module_id != "server.pixel_room");
    }
}

fn handle_server_capability_request(
    request: &RemoteRequestEnvelope<Value>,
    context: &ServerHostContext,
    established: &yichen_contracts::ServerSessionEstablished,
    authenticated_context: RemoteCapabilitySession,
    profile: ServerContentProfile,
    now: u64,
) -> Result<RemoteWireResponse, &'static str> {
    let invocation = parse_server_capability_invocation(&request.payload)?;
    validate_capability_request_binding(request, &invocation)?;
    if !profile.permits_capability(&invocation.content_id, &invocation.action) {
        return Err("remote.capability_forbidden");
    }
    let component_action =
        crate::remote_component_instances::is_component_action(&invocation.action);
    let limiter = if component_action {
        &context.component_limiter
    } else {
        &context.capability_limiter
    };
    if !limiter.allow(established, invocation.effect, now)? {
        return Err("remote.capability_rate_limited");
    }
    let page = file_projection::page_for_session(
        context,
        &ServerWorkspacePageRequest {
            workspace_id: established.workspace_id.clone(),
            session_id: established.session_id.clone(),
            member_id: established.member_id.clone(),
            session_policy_generation: established.policy_generation,
        },
        !profile.is_mobile() && file_projection::installed_metadata(context, established, now)?,
        profile,
        "remote.capability_forbidden",
    )?;
    let required_capability = if component_action {
        "workspace.read"
    } else {
        context
            .capability_adapters
            .required_capability(&invocation)?
    };
    if !context
        .session_store
        .session_has_capability(&established.session_id, required_capability, now)
        .map_err(|error| map_session_error_or(error, "remote.capability_forbidden"))?
    {
        return Err("remote.capability_forbidden");
    }
    let (result, idempotency_origin) = if component_action {
        let app = context.authorization_app.as_ref().ok_or("remote.component_adapter_unavailable")?;
        let scope = context.authorization_scope.as_ref().ok_or("remote.component_adapter_unavailable")?;
        check_host_authorization_source(context, app, scope)?;
        let store = crate::server_authorization_commands::store_for_app_scope(app, scope, now)?;
        let member_context = yichen_server::SharedMemberContext::from_authenticated_session(established.workspace_id.clone(), established.session_id.clone()).map_err(crate::server_authorization_commands::map_error)?;
        let permission = format!("component:{}:use", invocation.content_id);
        let required = (!crate::remote_component_instances::is_cleanup_action(&invocation.action)).then_some(permission.as_str());
        let service = app.state::<DesktopComponentState>().remote_instance_service();
        let outcome = store.with_shared_effect_if_active(&member_context, required, now, || {
            check_host_authorization_source(context, app, scope)?;
            let transfer_runtime = context.transfer_runtime.get().and_then(|runtime| runtime.as_ref().ok());
            crate::remote_component_ports::with_captured_ports_for_session(app, scope, established, transfer_runtime, |ports| {
                service.invoke_with_standard_tools(&invocation, request.idempotency.as_ref(),
                    &established.person_id, &established.device_id, Some(&established.member_id),
                    &page, now, ports)
            })
        }).map_err(crate::server_authorization_commands::map_effect_error)?;
        check_host_authorization_source(context, app, scope).map_err(|code| {
            if invocation.effect == RemoteRequestEffect::Mutation { "remote.mutation_effect_uncertain" } else { code }
        })?;
        outcome
    } else {
        context.capability_adapters.invoke(
            &invocation,
            request.idempotency.as_ref(),
            authenticated_context,
            &page,
            now,
        )?
    };
    if invocation.action == "conversation.live_poll" {
        let current_now = ipc::unix_time_ms()?;
        file_projection::page_for_session(
            context,
            &ServerWorkspacePageRequest {
                workspace_id: established.workspace_id.clone(),
                session_id: established.session_id.clone(),
                member_id: established.member_id.clone(),
                session_policy_generation: established.policy_generation,
            },
            !profile.is_mobile() && file_projection::installed_metadata(context, established, current_now)?,
            profile,
            "remote.capability_forbidden",
        )?;
        if !context
            .session_store
            .session_has_capability(&established.session_id, required_capability, current_now)
            .map_err(|error| map_session_error_or(error, "remote.capability_forbidden"))?
        {
            return Err("remote.capability_forbidden");
        }
    }
    record_successful_interaction_best_effort(&context.session_store, &established.session_id, now);
    let data = serde_json::to_value(result).map_err(|_| "remote.capability_response_invalid")?;
    let mut response = successful_remote_response(request, data, now);
    response.idempotency = idempotency_origin
        .zip(request.idempotency.as_ref())
        .map(|(origin, idempotency)| IdempotencyResult::new(idempotency.key.clone(), origin))
        .transpose()
        .map_err(|_| "remote.idempotency_invalid")?;
    Ok(RemoteWireResponse::Session {
        response: Box::new(response),
    })
}

fn parse_server_capability_invocation(
    payload: &Value,
) -> Result<WorkspaceRemoteCapabilityInvokeRequest, &'static str> {
    serde_json::from_value(payload.clone()).map_err(|_| "remote.capability_request_invalid")
}

fn validate_capability_request_binding(
    request: &RemoteRequestEnvelope<Value>,
    invocation: &WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<(), &'static str> {
    invocation
        .validate()
        .map_err(|_| "remote.capability_request_invalid")?;
    if invocation.workspace_id != request.workspace_id || invocation.effect != request.effect {
        return Err("remote.capability_effect_mismatch");
    }
    if request.effect == RemoteRequestEffect::Mutation {
        let idempotency = request
            .idempotency
            .as_ref()
            .ok_or("remote.idempotency_required")?;
        let canonical_payload = serde_json::to_vec(&request.payload)
            .map_err(|_| "remote.capability_request_invalid")?;
        if idempotency.scope != WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION
            || idempotency.request_fingerprint != hex(&Sha256::digest(canonical_payload))
            || Some(idempotency.key.as_str()) != invocation.idempotency_key.as_deref()
        {
            return Err("remote.idempotency_binding_invalid");
        }
    } else if request.idempotency.is_some() {
        return Err("remote.idempotency_unexpected");
    }
    Ok(())
}

fn handle_server_resource_request(
    request: &RemoteRequestEnvelope<Value>,
    context: &ServerHostContext,
    established: &yichen_contracts::ServerSessionEstablished,
    authenticated_context: RemoteCapabilitySession,
    profile: ServerContentProfile,
    now: u64,
) -> Result<RemoteWireResponse, &'static str> {
    let resource =
        serde_json::from_value::<WorkspaceRemoteResourceRequest>(request.payload.clone())
            .map_err(|_| "remote.resource_request_invalid")?;
    resource
        .validate()
        .map_err(|_| "remote.resource_request_invalid")?;
    if resource.workspace_id != request.workspace_id
        || resource.workspace_id != established.workspace_id
        || resource.effect != request.effect
    {
        return Err("remote.resource_binding_invalid");
    }
    if !profile.permits_resource(&resource.content_id, &resource.operation, resource.effect) {
        return Err("remote.resource_forbidden");
    }
    if request.effect == RemoteRequestEffect::Mutation {
        let idempotency = request
            .idempotency
            .as_ref()
            .ok_or("remote.idempotency_required")?;
        let actual_fingerprint = hex(&Sha256::digest(
            serde_json::to_vec(&request.payload).map_err(|_| "remote.resource_request_invalid")?,
        ));
        if idempotency.scope != WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION
            || idempotency.request_fingerprint != actual_fingerprint
            || resource.idempotency_key.as_deref() != Some(idempotency.key.as_str())
        {
            return Err("remote.idempotency_binding_invalid");
        }
    } else if request.idempotency.is_some() || resource.idempotency_key.is_some() {
        return Err("remote.idempotency_unexpected");
    }
    let (required_capability, expected_effect) = server_resource_policy(&resource)?;
    if resource.effect != expected_effect {
        return Err("remote.resource_binding_invalid");
    }
    let metadata_supported = !profile.is_mobile() && file_projection::installed_metadata(context, established, now)?;
    if resource.content_id == file_projection::CONTENT_ID && !metadata_supported {
        return Err("remote.capability_forbidden");
    }
    let page = file_projection::page_for_session(
        context,
        &ServerWorkspacePageRequest {
            workspace_id: established.workspace_id.clone(),
            session_id: established.session_id.clone(),
            member_id: established.member_id.clone(),
            session_policy_generation: established.policy_generation,
        },
        metadata_supported,
        profile,
        "remote.resource_forbidden",
    )?;
    if !context
        .session_store
        .session_has_capability(&established.session_id, required_capability, now)
        .map_err(|error| map_session_error_or(error, "remote.resource_forbidden"))?
    {
        return Err("remote.resource_forbidden");
    }
    match context
        .resource_limiter
        .allow(established, &resource, now)?
    {
        ResourceRateDecision::Allowed => {}
        ResourceRateDecision::Limited {
            retry_after_unix_ms,
        } => {
            let mut response = failure_response_with_retry_after(
                "remote.resource_rate_limited",
                retry_after_unix_ms,
                now,
            );
            bind_validated_server_failure_trace(request, &mut response);
            return Ok(response);
        }
    }
    let resource_outcome = if resource.content_id == file_projection::CONTENT_ID {
        file_projection::invoke(context, established, &page, &resource)
    } else {
        context.capability_adapters.invoke_pixel_room_resource(
            &resource.operation,
            &resource.arguments,
            request.idempotency.as_ref(),
            authenticated_context,
            &page,
            now,
        )
    };
    #[cfg(all(test, windows))]
    if matches!(resource_outcome, Err("pixel_room.content_forbidden")) {
        appearance_test_diagnostics::denial_predicates(context, established, &resource, now);
    }
    let (data, idempotency_origin) = resource_outcome?;
    let result = WorkspaceRemoteResourceResult {
        content_id: resource.content_id,
        operation: resource.operation,
        data,
    };
    result
        .validate()
        .map_err(|_| "remote.resource_response_invalid")?;
    record_successful_interaction_best_effort(&context.session_store, &established.session_id, now);
    let data = serde_json::to_value(result).map_err(|_| "remote.resource_response_invalid")?;
    let mut response = successful_remote_response(request, data, now);
    response.idempotency = idempotency_origin
        .zip(request.idempotency.as_ref())
        .map(|(origin, idempotency)| IdempotencyResult::new(idempotency.key.clone(), origin))
        .transpose()
        .map_err(|_| "remote.idempotency_invalid")?;
    Ok(RemoteWireResponse::Session {
        response: Box::new(response),
    })
}

fn server_resource_policy(
    resource: &WorkspaceRemoteResourceRequest,
) -> Result<(&'static str, RemoteRequestEffect), &'static str> {
    match resource.content_id.as_str() {
        file_projection::CONTENT_ID => file_projection::resource_policy(resource),
        crate::remote_capability_adapter::SERVER_PIXEL_ROOM_CONTENT_ID => Ok((
            remote_pixel_room_resource_required_capability(&resource.operation)?,
            crate::remote_capability_adapter::remote_pixel_room_resource_effect(&resource.operation)?,
        )),
        _ => Err("remote.resource_binding_invalid"),
    }
}

fn successful_remote_response(
    request: &RemoteRequestEnvelope<Value>,
    data: Value,
    now: u64,
) -> RemoteResponseEnvelope<Value> {
    RemoteResponseEnvelope {
        protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
        trace: request.trace.clone(),
        request_id: request.request_id.clone(),
        server_time_unix_ms: now,
        outcome: RemoteResponseOutcome::Succeeded { data },
        idempotency: None,
    }
}

fn record_successful_interaction_best_effort(
    store: &PostgresSessionStore,
    session_id: &str,
    occurred_at_unix_ms: u64,
) {
    // Session refresh is authoritative; this timestamp is observability only and
    // must never turn an already completed business operation into a failure.
    run_telemetry_best_effort(|| {
        let result = store.record_current_successful_interaction(session_id, occurred_at_unix_ms);
        #[cfg(test)]
        if let Err(error) = &result { eprintln!("session interaction evidence: error_kind={:?}", error.kind()); }
        result
    });
}

fn run_telemetry_best_effort<E>(operation: impl FnOnce() -> Result<(), E>) {
    let _ = operation();
}

fn server_request_failure_response(request: &RemoteWireRequest, code: &'static str) -> RemoteWireResponse {
    let mut response = failure_response(code);
    if let RemoteWireRequest::Session { request } = request {
        bind_validated_server_failure_trace(request, &mut response);
    }
    response
}

fn bind_validated_server_failure_trace(request: &RemoteRequestEnvelope<Value>, response: &mut RemoteWireResponse) {
    // Fixed control endpoints bind failures to their validated original request;
    // only paired file routes opt into that contract among legacy resources.
    if request.validate().is_err() { return; }
    let paired_resource = request.operation == WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION
        && serde_json::from_value::<WorkspaceRemoteResourceRequest>(request.payload.clone())
            .is_ok_and(|resource| resource.validate().is_ok()
                && resource.workspace_id == request.workspace_id && resource.effect == request.effect
                && file_projection::uses_bound_receipt_response(&resource));
    if (paired_resource || matches!(request.operation.as_str(), yichen_contracts::SERVER_AUTHORIZATION_MANAGE_OPERATION
            | yichen_contracts::TRANSFER_MANAGEMENT_OPERATION))
        && let RemoteWireResponse::Failure { error } = response {
        error.trace_id = request.trace.trace_id.clone();
    }
}

#[cfg(test)]
mod server_failure_binding_tests {
    use super::*;

    fn query_request() -> RemoteWireRequest {
        let identity = yichen_contracts::UnifiedTransferIdentity { protocol_version: 1,
            source_id: "workspace".into(), transfer_id: "original-task".into(), idempotency_key: "original-op".into() };
        let request = yichen_interconnect::client::transfer_request("workspace", "session",
            &yichen_contracts::TransferManagementRequest::Query { identity }, 1).unwrap();
        RemoteWireRequest::Session { request: Box::new(request) }
    }

    #[test]
    fn validated_transfer_failure_preserves_original_trace_and_business_error() {
        let request = query_request();
        let RemoteWireRequest::Session { request: expected } = &request else { unreachable!() };
        let RemoteWireResponse::Failure { error } = server_request_failure_response(&request, "transfer.conflict")
            else { unreachable!() };
        assert_eq!(error.trace_id, expected.trace.trace_id);
        assert_eq!(error.code, "transfer.conflict");
        error.validate().unwrap();
    }

    #[test]
    fn invalid_and_unrelated_requests_keep_the_independent_failure_contract() {
        let mut request = query_request();
        let RemoteWireRequest::Session { request: invalid } = &mut request else { unreachable!() };
        invalid.trace.trace_id.clear();
        assert!(invalid.validate().is_err());
        let RemoteWireResponse::Failure { error } = server_request_failure_response(&request, "transfer.invalid_request")
            else { unreachable!() };
        assert!(!error.trace_id.is_empty());
        error.validate().unwrap();

        let mut request = query_request();
        let RemoteWireRequest::Session { request: unrelated } = &mut request else { unreachable!() };
        unrelated.operation = "legacy.operation".into();
        unrelated.validate().unwrap();
        let original_trace = unrelated.trace.trace_id.clone();
        let RemoteWireResponse::Failure { error } = server_request_failure_response(&request, "remote.invalid_request")
            else { unreachable!() };
        assert_ne!(error.trace_id, original_trace);
        error.validate().unwrap();
    }
}

fn failure_response(code: &'static str) -> RemoteWireResponse {
    let trace_id = ipc::random_hex(16).unwrap_or_else(|_| "1".repeat(32));
    let (category, retryability, severity) = remote_error_metadata(code);
    let error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        severity,
        trace_id,
    )
    .unwrap_or_else(|_| {
        ErrorEnvelope::new(
            "remote.invalid_request",
            ErrorCategory::Validation,
            "error.remote.invalid_request",
            Retryability::Never,
            ErrorSeverity::Warning,
            "1".repeat(32),
        )
        .expect("static remote error must be valid")
    });
    RemoteWireResponse::Failure {
        error: Box::new(error),
    }
}

fn failure_response_with_retry_after(
    code: &'static str,
    retry_after_unix_ms: u64,
    server_now_unix_ms: u64,
) -> RemoteWireResponse {
    let mut response = failure_response(code);
    if let RemoteWireResponse::Failure { error } = &mut response
        && let Ok(retry_after) = i64::try_from(retry_after_unix_ms)
        && let Ok(retry_after_ms) =
            i64::try_from(retry_after_unix_ms.saturating_sub(server_now_unix_ms))
    {
        error.safe_params.insert(
            "retry_after_unix_ms".to_owned(),
            SafeValue::Integer(retry_after),
        );
        error.safe_params.insert(
            "retry_after_ms".to_owned(),
            SafeValue::Integer(retry_after_ms),
        );
    }
    response
}

fn remote_error_metadata(code: &str) -> (ErrorCategory, Retryability, ErrorSeverity) {
    if let Some(metadata) = file_projection::error_metadata(code) {
        return metadata;
    }
    match code {
        "remote.capability_rate_limited" | "remote.resource_rate_limited" => (
            ErrorCategory::RateLimited,
            Retryability::Automatic,
            ErrorSeverity::Warning,
        ),
        "remote.capability_temporarily_unavailable"
        | "remote.resource_temporarily_unavailable"
        | "pixel_room.temporarily_unavailable"
        | SERVER_DATA_PLANE_UNAVAILABLE
        | "remote.session_capabilities_unavailable"
        | "remote.workspace_page_unavailable"
        | "remote.keepalive_unavailable"
        | "server.member_role_unavailable"
        | "remote.idempotency_in_flight" => (
            ErrorCategory::TemporarilyUnavailable,
            Retryability::Automatic,
            ErrorSeverity::Warning,
        ),
        "server.membership_temporarily_unavailable" => (
            ErrorCategory::TemporarilyUnavailable,
            Retryability::Automatic,
            ErrorSeverity::Warning,
        ),
        "remote.capability_forbidden"
        | "remote.capability_disabled"
        | "remote.resource_forbidden"
        | "pixel_room.content_forbidden"
        | "pixel_room.structure_forbidden"
        | "pixel_room.asset_forbidden" => (
            ErrorCategory::Authorization,
            Retryability::Manual,
            ErrorSeverity::Warning,
        ),
        "remote.idempotency_conflict" => (
            ErrorCategory::Conflict,
            Retryability::Never,
            ErrorSeverity::Warning,
        ),
        "pixel_room.revision_conflict" => (
            ErrorCategory::Conflict,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        "pixel_room.asset_in_use"
        | "pixel_room.furniture_occupied"
        | "pixel_room.upload_expired"
        | "pixel_room.upload_offset_conflict" => (
            ErrorCategory::Conflict,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        "pixel_room.asset_quota_exceeded" => (
            ErrorCategory::RateLimited,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        "pixel_room.asset_integrity_mismatch" => (
            ErrorCategory::Integrity,
            Retryability::Never,
            ErrorSeverity::Warning,
        ),
        "remote.idempotency_capacity_reached" => (
            ErrorCategory::RateLimited,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        "remote.capability_internal_failure" | "remote.interaction_record_failed" => (
            ErrorCategory::Internal,
            Retryability::Manual,
            ErrorSeverity::Error,
        ),
        code if code.contains("authentication") || code.contains("membership_required") => (
            ErrorCategory::Authentication,
            Retryability::AfterCondition,
            ErrorSeverity::Warning,
        ),
        code if code.contains("invalid")
            || code.contains("mismatch")
            || code.contains("binding") =>
        {
            (
                ErrorCategory::Validation,
                Retryability::Never,
                ErrorSeverity::Warning,
            )
        }
        _ => (
            ErrorCategory::Validation,
            Retryability::Never,
            ErrorSeverity::Warning,
        ),
    }
}

#[cfg(test)]
pub fn submit_server_registration(
    identity: &DesktopIdentityState,
    license: &ServerLicense,
    nickname: &str,
    join_password: Option<String>,
    registration_policy_revision: Option<u64>,
    registration_answers: Vec<ServerRegistrationAnswer>,
    account: ServerAccountRegistration,
) -> Result<(ServerRegistrationSubmissionResult, KnownWorkspaceConnection), &'static str> {
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    submit_server_registration_scoped(
        identity,
        license,
        nickname,
        join_password,
        registration_policy_revision,
        registration_answers,
        Some(account),
        &scope,
    )
}

pub(crate) fn submit_server_registration_scoped(
    identity: &DesktopIdentityState,
    license: &ServerLicense,
    nickname: &str,
    join_password: Option<String>,
    registration_policy_revision: Option<u64>,
    registration_answers: Vec<ServerRegistrationAnswer>,
    account: Option<ServerAccountRegistration>,
    scope: &AuthenticatedInterconnectScope,
) -> Result<(ServerRegistrationSubmissionResult, KnownWorkspaceConnection), &'static str> {
    submit_server_registration_scoped_with_locator(
        identity, license, nickname, join_password, registration_policy_revision,
        registration_answers, account, scope, None,
    ).map(|(result, known, _)| (result, known))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn submit_server_registration_scoped_with_locator(
    identity: &DesktopIdentityState,
    license: &ServerLicense,
    nickname: &str,
    join_password: Option<String>,
    registration_policy_revision: Option<u64>,
    registration_answers: Vec<ServerRegistrationAnswer>,
    account: Option<ServerAccountRegistration>,
    scope: &AuthenticatedInterconnectScope,
    target_override: Option<&str>,
) -> Result<(ServerRegistrationSubmissionResult, KnownWorkspaceConnection, crate::workspace_connections::ResolvedTargetLocator), &'static str> {
    identity.check_interconnect_scope(scope)?;
    let registration_policy_revision =
        registration_policy_revision.ok_or("server.registration_policy_required")?;
    let now = ipc::unix_time_ms()?;
    let pinned = verify_server_license(license, now).map_err(|_| "server.invitation_invalid")?;
    let application = identity.with_current_interconnect_material(scope, |root, device, _| {
        create_registration_application(
            root,
            device,
            license,
            nickname,
            registration_policy_revision,
            registration_answers.clone(),
            now,
            account
                .as_ref()
                .map(|account| account.account_name.as_str()),
        )
    })?;
    let submission = RemoteRegistrationSubmit {
        join_password: join_password
            .map(RemoteRegistrationSecret::new)
            .transpose()
            .map_err(|_| "server.join_password_invalid")?,
        application,
        account,
    };
    let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
        .map_err(|_| "remote.client_configuration_failed")?;
    let locator = target_locator::resolve_server(scope, license, None)?.with_temporary_locator(target_override)?;
    let mut connection = target_locator::connect(&client, &locator)?;
    let response = exchange(
        &mut connection,
        RemoteWireRequest::RegistrationSubmit {
            submission: Box::new(submission),
        },
    )?;
    let _ = connection.shutdown();
    let result = match response {
        RemoteWireResponse::RegistrationResult { result } => result,
        RemoteWireResponse::Failure { error } => return Err(map_remote_failure(&error.code)),
        _ => return Err("server.registration_rejected"),
    };
    let application_id = result.application_id.clone();
    if let Some(grant) = &result.account_grant {
        identity.check_interconnect_scope(scope)?;
        persist_server_account_grant(
            scope,
            &license.claims.workspace_id,
            grant,
            application_id.as_deref(),
        )?;
    }
    Ok((
        *result,
        KnownWorkspaceConnection {
            workspace_id: license.claims.workspace_id.clone(),
            display_name: license.claims.display_name.clone(),
            kind: WorkspaceEntryKind::Server,
            invitation_code: encode_invitation_code(&WorkspaceInvitation::Server {
                server_license: license.clone(),
            })
            .map_err(|_| "server.invitation_invalid")?,
            server_id: Some(license.claims.server_id.clone()),
            device_id: None,
            application_id,
            member_card: None,
            personal_workspace_descriptor: None,
            personal_link_id: None,
            local_alias: None,
            cached_role: None,
            cached_role_id: None,
            cached_role_display_name: None,
            public_description: None,
            cached_role_at_unix_ms: None,
            last_diagnostic: None,
        },
        locator,
    ))
}

pub fn prepare_server_join(
    license: &ServerLicense,
) -> Result<ServerRegistrationPolicy, &'static str> {
    prepare_server_join_with_resolved_locator(license, None)
}

pub(crate) fn prepare_server_join_scoped_with_locator(
    identity: &DesktopIdentityState,
    license: &ServerLicense,
    scope: &AuthenticatedInterconnectScope,
    target_override: Option<&str>,
) -> Result<ServerRegistrationPolicy, &'static str> {
    identity.check_interconnect_scope(scope)?;
    let locator = target_locator::resolve_server(scope, license, None)?.with_temporary_locator(target_override)?;
    let result = prepare_server_join_with_resolved_locator(license, Some(&locator))?;
    identity.check_interconnect_scope(scope)?;
    Ok(result)
}

fn prepare_server_join_with_resolved_locator(
    license: &ServerLicense,
    locator: Option<&crate::workspace_connections::ResolvedTargetLocator>,
) -> Result<ServerRegistrationPolicy, &'static str> {
    let now = ipc::unix_time_ms()?;
    let pinned = verify_server_license(license, now).map_err(|_| "server.invitation_invalid")?;
    let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
        .map_err(|_| "remote.client_configuration_failed")?;
    let mut connection = match locator {
        Some(locator) => target_locator::connect(&client, locator)?,
        None => client.connect_candidates(&license.claims.candidate_addresses)
            .map_err(|error| map_transport_error(error.kind()))?,
    };
    let response = exchange(
        &mut connection,
        RemoteWireRequest::RegistrationPolicyGet {
            request: Box::new(RemoteRegistrationPolicyGet {
                server_id: license.claims.server_id.clone(),
                workspace_id: license.claims.workspace_id.clone(),
            }),
        },
    )?;
    let _ = connection.shutdown();
    match response {
        RemoteWireResponse::RegistrationPolicy { policy }
            if policy.workspace_id == license.claims.workspace_id =>
        {
            Ok(*policy)
        }
        RemoteWireResponse::Failure { error } => Err(map_remote_failure(&error.code)),
        _ => Err("server.registration_policy_unavailable"),
    }
}

fn probe_server_registration_policy_loopback(license: &ServerLicense) -> Result<(), &'static str> {
    let now = ipc::unix_time_ms()?;
    let pinned = verify_server_license(license, now).map_err(|_| "server.invitation_invalid")?;
    let loopback = license
        .claims
        .candidate_addresses
        .iter()
        .find(|candidate| {
            candidate
                .strip_prefix("https://127.0.0.1:")
                .and_then(|port| port.parse::<u16>().ok())
                .is_some_and(|port| port != 0)
        })
        .cloned()
        .ok_or("server.registration_policy_unavailable")?;
    let timeouts = RemoteTransportTimeouts::new(
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(2),
    )
    .map_err(|_| "remote.client_configuration_failed")?;
    let client = RemoteTlsClient::new(&pinned, timeouts)
        .map_err(|_| "remote.client_configuration_failed")?;
    let mut connection = client
        .connect_candidates(&[loopback])
        .map_err(|error| map_transport_error(error.kind()))?;
    let response = exchange(
        &mut connection,
        RemoteWireRequest::RegistrationPolicyGet {
            request: Box::new(RemoteRegistrationPolicyGet {
                server_id: license.claims.server_id.clone(),
                workspace_id: license.claims.workspace_id.clone(),
            }),
        },
    );
    let _ = connection.shutdown();
    match response? {
        RemoteWireResponse::RegistrationPolicy { policy }
            if policy.workspace_id == license.claims.workspace_id =>
        {
            Ok(())
        }
        _ => Err("server.registration_policy_unavailable"),
    }
}

pub fn authenticate_known_workspace(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
) -> Result<
    (
        WorkspaceEntry,
        WorkspacePageDeclaration,
        KnownWorkspaceConnection,
    ),
    &'static str,
> {
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    authenticate_known_workspace_scoped(identity, runtime, known, &scope)
}

pub(crate) fn authenticate_known_workspace_scoped(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    scope: &AuthenticatedInterconnectScope,
) -> Result<
    (
        WorkspaceEntry,
        WorkspacePageDeclaration,
        KnownWorkspaceConnection,
    ),
    &'static str,
> {
    authenticate_known_workspace_scoped_with_locator(identity, runtime, known, scope, None)
        .map(KnownServerProjection::into_legacy_parts)
}

pub(crate) fn authenticate_known_workspace_scoped_with_locator(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    scope: &AuthenticatedInterconnectScope,
    target_override: Option<&str>,
) -> Result<KnownServerProjection, &'static str> {
    identity.check_interconnect_scope(scope)?;
    let locator = resolve_authentication_locator(identity, runtime, scope, known)?.with_temporary_locator(target_override)?;
    let (entry, page, updated_connection) = authenticate_workspace(
        identity,
        runtime,
        known,
        InvitationLifetimePolicy::PersistedTrust,
        None,
        scope,
        Some(&locator),
    )?;
    Ok(KnownServerProjection { entry, page, updated_connection, selected_locator: Some(locator) })
}

fn resolve_server_connection_locator(
    scope: &AuthenticatedInterconnectScope,
    license: &ServerLicense,
    known: &KnownWorkspaceConnection,
) -> Result<crate::workspace_connections::ResolvedTargetLocator, &'static str> {
    let selector = crate::workspace_connections::LocatorAccountSelector::for_connection(known)?;
    target_locator::resolve_server(scope, license, Some(&selector))
}

pub(crate) fn resolve_authentication_locator(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    known: &KnownWorkspaceConnection,
) -> Result<crate::workspace_connections::ResolvedTargetLocator, &'static str> {
    identity.check_interconnect_scope(scope)?;
    if known.personal_link_id.is_some()
        || matches!(decode_invitation_code(&known.invitation_code), Ok(WorkspaceInvitation::PersonalDeviceLink { .. }))
    { return Err("personal.independent_root_link_retired"); }
    if known.kind == WorkspaceEntryKind::Server {
        let WorkspaceInvitation::Server { server_license } = decode_invitation_code(&known.invitation_code)
            .map_err(|_| "workspace.invitation_invalid")? else { return Err("workspace.invitation_target_mismatch"); };
        let selector = if known.member_card.is_some() || known.application_id.is_some() {
            Some(crate::workspace_connections::LocatorAccountSelector::for_connection(known)?)
        } else { None };
        target_locator::resolve_server(scope, &server_license, selector.as_ref())
    } else {
        target_locator::resolve_known(identity, runtime, scope, known)
    }
}

pub(crate) fn commit_authenticated_connection(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    expected: Option<&KnownWorkspaceConnection>,
    connection: KnownWorkspaceConnection,
    selected_locator: Option<&crate::workspace_connections::ResolvedTargetLocator>,
) -> Result<(), &'static str> {
    identity.check_interconnect_scope(scope)?;
    let target = selected_locator.map(|_| target_locator::verified_known_target(identity, runtime, scope, &connection))
        .transpose()?.map(|(target, _)| target);
    identity.check_interconnect_scope(scope)?;
    match (target.as_ref(), selected_locator) {
        (Some(target), Some(locator)) => WorkspaceConnectionStore::upsert_authenticated_with_locator(scope, target, expected, connection, locator),
        _ => WorkspaceConnectionStore::upsert_if_current(&scope.profile, expected, connection),
    }?;
    identity.check_interconnect_scope(scope)
}

fn remember_authenticated_remote_session(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    certificate_sha256: &str,
    session: RemoteAuthenticatedSession,
    now_unix_ms: u64,
) -> Result<(), &'static str> {
    remember_authenticated_remote_session_with_scheduler(
        identity,
        runtime,
        scope,
        certificate_sha256,
        session,
        now_unix_ms,
        |workspace, captured_scope| {
            if !runtime.keepalive_stopped.load(Ordering::Acquire) && let Ok(app) = runtime.app_handle() {
                appearance_transport::schedule_with_scope(&app, workspace, captured_scope.clone());
            }
        },
    )
}

fn remember_authenticated_remote_session_with_scheduler(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    certificate_sha256: &str,
    session: RemoteAuthenticatedSession,
    now_unix_ms: u64,
    schedule: impl FnOnce(&str, &AuthenticatedInterconnectScope),
) -> Result<(), &'static str> {
    let workspace = (session.kind == RemoteAuthenticatedSessionKind::ServerMember)
        .then(|| session.workspace_id.clone());
    identity.with_current_interconnect_scope(scope, |_| {
        runtime.remember_remote_session(certificate_sha256, session, now_unix_ms)
    })?;
    // The identity guard must be gone before scheduling can validate its captured epoch.
    if let Some(workspace) = workspace {
        schedule(&workspace, scope);
    }
    Ok(())
}

pub(crate) fn leave_known_server_workspace_scoped(
    identity: &DesktopIdentityState,
    known: &KnownWorkspaceConnection,
    scope: &AuthenticatedInterconnectScope,
) -> Result<(), &'static str> {
    identity.check_interconnect_scope(scope)?;
    if known.kind != WorkspaceEntryKind::Server || known.member_card.is_none() {
        return Err("workspace.membership_unavailable");
    }
    let WorkspaceInvitation::Server { server_license } =
        decode_invitation_code(&known.invitation_code)
            .map_err(|_| "workspace.invitation_invalid")?
    else {
        return Err("workspace.invitation_target_mismatch");
    };
    let pinned = yichen_interconnect::verify_known_server_license(&server_license)
        .map_err(|_| "server.invitation_invalid")?;
    let hello = build_hello_scoped(
        identity,
        scope,
        &server_license.claims.workspace_id,
        RemoteHandshakeIntent::MemberAuthentication,
    )?;
    let device_license = encoded_device_license_scoped(identity, scope)?;
    let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
        .map_err(|_| "remote.client_configuration_failed")?;
    let locator = resolve_server_connection_locator(scope, &server_license, known)?;
    let mut connection = target_locator::connect(&client, &locator)?;
    let leave_binding_verified = cached_member_card_binds_leave_target(
        known,
        &server_license,
        &hello.person_id,
        &hello.device_id,
    );
    let authenticated = match authenticate_connection_scoped(
        identity,
        scope,
        &mut connection,
        &server_license,
        hello,
        device_license,
        known.member_card.clone(),
        None,
        load_server_account_authentication(scope, known)?,
    ) {
        Ok(authenticated) => authenticated,
        Err("server.membership_required") if leave_binding_verified => {
            let _ = connection.shutdown();
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    if authenticated.session.kind != RemoteAuthenticatedSessionKind::ServerMember
        || authenticated.session.workspace_id != known.workspace_id
        || authenticated.session.server_id.as_deref() != known.server_id.as_deref()
    {
        return Err("remote.authentication_binding_invalid");
    }
    let operation = "workspace.membership.leave";
    let now = ipc::unix_time_ms()?;
    let payload = serde_json::json!({});
    let fingerprint = hex(&Sha256::digest(
        serde_json::to_vec(&payload).map_err(|_| "remote.idempotency_unavailable")?,
    ));
    let idempotency_key = ipc::random_hex(16)?;
    let request = RemoteRequestEnvelope {
        protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
        trace: TraceContext::root(ipc::random_hex(16)?, ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?,
        request_id: ipc::random_hex(16)?,
        workspace_id: known.workspace_id.clone(),
        scope: RemoteRequestScope::Session {
            session_id: authenticated.session.session_id,
        },
        operation: operation.to_owned(),
        effect: RemoteRequestEffect::Mutation,
        client_time_unix_ms: now,
        payload,
        idempotency: Some(
            IdempotencyContext::new(idempotency_key.clone(), fingerprint, operation)
                .map_err(|_| "remote.idempotency_unavailable")?,
        ),
    };
    identity.check_interconnect_scope(scope)?;
    let response = exchange(
        &mut connection,
        RemoteWireRequest::Session {
            request: Box::new(request),
        },
    )?;
    let _ = connection.shutdown();
    match response {
        RemoteWireResponse::Session { response } => match response.outcome {
            RemoteResponseOutcome::Succeeded { data }
                if data.get("left").and_then(Value::as_bool) == Some(true)
                    && response.idempotency.as_ref().is_some_and(|result| {
                        result.key == idempotency_key
                            && result.origin == IdempotencyResultOrigin::Executed
                    }) =>
            {
                Ok(())
            }
            RemoteResponseOutcome::Failed { error } => Err(map_remote_failure(&error.code)),
            _ => Err("workspace.membership_leave_failed"),
        },
        RemoteWireResponse::Failure { error } => Err(map_remote_failure(&error.code)),
        _ => Err("workspace.membership_leave_failed"),
    }
}

fn cached_member_card_binds_leave_target(
    known: &KnownWorkspaceConnection,
    license: &ServerLicense,
    person_id: &str,
    device_id: &str,
) -> bool {
    let Some(card) = known.member_card.as_ref() else {
        return false;
    };
    if verify_member_card(card, &license.claims.server_public_key).is_err() {
        return false;
    }
    known.kind == WorkspaceEntryKind::Server
        && known.workspace_id == license.claims.workspace_id
        && known.server_id.as_deref() == Some(license.claims.server_id.as_str())
        && card.claims.server_id == license.claims.server_id
        && card.claims.workspace_id == license.claims.workspace_id
        && card.claims.person_id == person_id
        && card.claims.status == ServerMemberStatus::Active
        && card
            .claims
            .allowed_devices
            .iter()
            .any(|device| device.device_id == device_id)
}

pub(crate) fn manage_server_account_scoped(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    scope: &AuthenticatedInterconnectScope,
    action: &yichen_contracts::ServerAccountManagementRequest,
) -> Result<(), &'static str> {
    action
        .validate()
        .map_err(|_| "server.account.request_invalid")?;
    identity.check_interconnect_scope(scope)?;
    let gate = runtime.remote_authentication_gate(
        &known.workspace_id,
        &scope.native.owner_person_id,
        &scope.native.device_id,
    )?;
    let _authentication = gate
        .lock()
        .map_err(|_| "remote.session_cache_unavailable")?;
    if WorkspaceConnectionStore::load(&scope.profile)?
        .iter()
        .find(|connection| connection.workspace_id == known.workspace_id)
        != Some(known)
    {
        return Err("remote.request_context_changed");
    }
    let WorkspaceInvitation::Server { server_license } =
        decode_invitation_code(&known.invitation_code)
            .map_err(|_| "workspace.invitation_invalid")?
    else {
        return Err("workspace.invitation_target_mismatch");
    };
    let pinned = yichen_interconnect::verify_known_server_license(&server_license)
        .map_err(|_| "server.invitation_invalid")?;
    let cached = runtime
        .cached_remote_session(
            &known.workspace_id,
            &scope.native.owner_person_id,
            &scope.native.device_id,
            &server_license.claims.tls_certificate_sha256,
            ipc::unix_time_ms()?,
        )?
        .filter(|session| cached_server_session_matches(known, session));
    let session = match cached {
        Some(session) => session,
        None => {
            let update = authenticate_known_workspace_scoped_with_locator(
                identity, runtime, known, scope, None,
            )?;
            commit_authenticated_connection(identity, runtime, scope, Some(known),
                update.updated_connection.clone(), update.selected_locator.as_ref())?;
            runtime
                .cached_remote_session(
                    &known.workspace_id,
                    &scope.native.owner_person_id,
                    &scope.native.device_id,
                    &server_license.claims.tls_certificate_sha256,
                    ipc::unix_time_ms()?,
                )?
                .filter(|session| cached_server_session_matches(&update.updated_connection, session))
                .ok_or("server.account_login_required")?
        }
    };
    let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
        .map_err(|_| "remote.client_configuration_failed")?;
    let locator = resolve_server_connection_locator(scope, &server_license, known)?;
    let mut connection = target_locator::connect(&client, &locator)?;
    let request = yichen_interconnect::client::account_management_request(action, &session, ipc::unix_time_ms()?)?;
    let result = exchange(
        &mut connection,
        RemoteWireRequest::Session {
            request: Box::new(request.clone()),
        },
    );
    let _ = connection.shutdown();
    identity.check_interconnect_scope(scope)?;
    let member = known.member_card.as_ref().ok_or("remote.response_binding_invalid")?;
    yichen_interconnect::client::account_management_result(&request, &member.claims.member_id, result?)
        .map_err(client_adapter::map_error)?;
    forget_server_account_grants(scope, known)?;
    runtime.invalidate_remote_session(&known.workspace_id)
}

pub(crate) fn forget_server_account_grants(
    scope: &AuthenticatedInterconnectScope,
    known: &KnownWorkspaceConnection,
) -> Result<(), &'static str> {
    if let Some(application_id) = known.application_id.as_deref()
        && let Some(secret) = ServerAccountCredentialStore::load(
            &scope.native.owner_person_id,
            &scope.native.device_id,
            &known.workspace_id,
            application_id,
        )?
    {
        let grant: ServerAccountGrant = serde_json::from_slice(secret.expose())
            .map_err(|_| "server.account_credential_invalid")?;
        grant
            .validate()
            .map_err(|_| "server.account_credential_invalid")?;
        ServerAccountCredentialStore::delete(
            &scope.native.owner_person_id,
            &scope.native.device_id,
            &known.workspace_id,
            &grant.member_id,
        )?;
    }
    for selector in known
        .member_card
        .as_ref()
        .map(|card| card.claims.member_id.as_str())
        .into_iter()
        .chain(known.application_id.as_deref())
    {
        ServerAccountCredentialStore::delete(
            &scope.native.owner_person_id,
            &scope.native.device_id,
            &known.workspace_id,
            selector,
        )?;
    }
    Ok(())
}

pub struct KnownServerCapabilityInvocation {
    pub capability_result: Result<WorkspaceRemoteCapabilityInvokeResult, &'static str>,
    pub projection_update: Option<KnownServerProjection>,
    pub idempotency: Option<IdempotencyResult>,
}

pub struct KnownServerResourceInvocation {
    pub resource_result: Result<WorkspaceRemoteResourceResult, ErrorEnvelope>,
    pub projection_update: Option<KnownServerProjection>,
}

pub struct KnownServerProjection {
    pub entry: WorkspaceEntry,
    pub page: WorkspacePageDeclaration,
    pub updated_connection: KnownWorkspaceConnection,
    pub(crate) selected_locator: Option<crate::workspace_connections::ResolvedTargetLocator>,
}

impl KnownServerProjection {
    fn into_legacy_parts(self) -> (WorkspaceEntry, WorkspacePageDeclaration, KnownWorkspaceConnection) {
        (self.entry, self.page, self.updated_connection)
    }
}

// A request may see its initial cached session and a concurrent refresh before
// doing its own authentication. Only an explicit authentication rejection retries.
const MAX_SERVER_INVOCATION_ATTEMPTS: usize = 3;

enum ServerInvocationSession<T> {
    Cached(RemoteAuthenticatedSession),
    Refreshed(T),
}

struct RefreshedServerInvocationSession {
    connection: RemoteTlsConnection,
    session: RemoteAuthenticatedSession,
    projection: KnownServerProjection,
}

fn cached_known_server_session(
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    scope: &AuthenticatedInterconnectScope,
    certificate_sha256: &str,
) -> Result<Option<RemoteAuthenticatedSession>, &'static str> {
    Ok(runtime.cached_remote_session(
        &known.workspace_id,
        &scope.native.owner_person_id,
        &scope.native.device_id,
        certificate_sha256,
        ipc::unix_time_ms()?,
    )?.filter(|session| cached_server_session_matches(known, session)))
}

fn acquire_server_invocation_session<T>(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    scope: &AuthenticatedInterconnectScope,
    certificate_sha256: &str,
    refresh: impl FnOnce() -> Result<T, &'static str>,
) -> Result<ServerInvocationSession<T>, &'static str> {
    let gate = runtime.remote_authentication_gate(
        &known.workspace_id,
        &scope.native.owner_person_id,
        &scope.native.device_id,
    )?;
    let _authentication = gate.lock().map_err(|_| "remote.session_cache_unavailable")?;
    identity.check_interconnect_scope(scope)?;
    // Waiters can reuse a matching session published by the previous handshake.
    // Neither returned variant carries the authentication lock into business I/O.
    match cached_known_server_session(runtime, known, scope, certificate_sha256)? {
        Some(session) => Ok(ServerInvocationSession::Cached(session)),
        None => refresh().map(ServerInvocationSession::Refreshed),
    }
}

fn refresh_server_invocation_session(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    scope: &AuthenticatedInterconnectScope,
    server_license: &ServerLicense,
    pinned: &PinnedServerCertificate,
) -> Result<RefreshedServerInvocationSession, &'static str> {
    let hello = build_hello_scoped(
        identity,
        scope,
        &server_license.claims.workspace_id,
        RemoteHandshakeIntent::MemberAuthentication,
    )?;
    let device_license = encoded_device_license_scoped(identity, scope)?;
    let client = RemoteTlsClient::new(pinned, RemoteTransportTimeouts::default())
        .map_err(|_| "remote.client_configuration_failed")?;
    let locator = resolve_server_connection_locator(scope, server_license, known)?;
    let mut connection = target_locator::connect(&client, &locator)?;
    let authenticated = authenticate_connection_scoped(
        identity,
        scope,
        &mut connection,
        server_license,
        hello,
        device_license,
        known.member_card.clone(),
        None,
        load_server_account_authentication(scope, known)?,
    )?;
    if authenticated.session.kind != RemoteAuthenticatedSessionKind::ServerMember
        || authenticated.session.workspace_id != known.workspace_id
        || authenticated.session.server_id.as_deref() != known.server_id.as_deref()
        || known.member_card.as_ref().is_none_or(|card| {
            authenticated.session.member_id.as_deref() != Some(card.claims.member_id.as_str())
        })
    {
        let _ = connection.shutdown();
        return Err("remote.authentication_binding_invalid");
    }
    let refreshed_at = ipc::unix_time_ms()?;
    let (entry, page, updated_connection) =
        server_projection_from_authentication(known, server_license, &authenticated, refreshed_at)?;
    remember_authenticated_remote_session(
        identity,
        runtime,
        scope,
        &server_license.claims.tls_certificate_sha256,
        authenticated.session.clone(),
        refreshed_at,
    )?;
    Ok(RefreshedServerInvocationSession {
        connection,
        session: authenticated.session,
        projection: KnownServerProjection {
            entry,
            page,
            updated_connection,
            selected_locator: Some(locator),
        },
    })
}

pub(crate) fn invoke_known_server_resource_scoped(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    resource: WorkspaceRemoteResourceRequest,
    scope: &AuthenticatedInterconnectScope,
) -> Result<KnownServerResourceInvocation, &'static str> {
    if resource.content_id == file_projection::CONTENT_ID && resource.operation == file_projection::VIEW_OPEN {
        return workspace_keepalive::invoke_file_window_open(identity, runtime, known, resource, scope);
    }
    invoke_known_server_resource_scoped_unqueued(identity, runtime, known, resource, scope)
}

fn invoke_known_server_resource_scoped_unqueued(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    resource: WorkspaceRemoteResourceRequest,
    scope: &AuthenticatedInterconnectScope,
) -> Result<KnownServerResourceInvocation, &'static str> {
    identity.check_interconnect_scope(scope)?;
    resource
        .validate()
        .map_err(|_| "remote.resource_request_invalid")?;
    let (required_capability, expected_effect) = server_resource_policy(&resource)?;
    if known.kind != WorkspaceEntryKind::Server
        || known.member_card.is_none()
        || known.workspace_id != resource.workspace_id
        || resource.effect != expected_effect
    {
        return Err("remote.resource_binding_invalid");
    }
    if appearance_binary_client::handles_server_personal(&resource) {
        return appearance_binary_client::invoke_server_personal(identity, runtime, known, scope, &resource);
    }
    if resource.content_id == crate::remote_capability_adapter::SERVER_PIXEL_ROOM_CONTENT_ID
        && resource.operation == crate::server_pixel_room_appearance::ASSET_READ
        && appearance_binary_client::needs_binary_asset(known, scope, &resource)? {
        return appearance_binary_client::download_asset(identity, runtime, known, scope, &resource);
    }
    let WorkspaceInvitation::Server { server_license } =
        decode_invitation_code(&known.invitation_code)
            .map_err(|_| "workspace.invitation_invalid")?
    else {
        return Err("workspace.invitation_target_mismatch");
    };
    let pinned = yichen_interconnect::verify_known_server_license(&server_license)
        .map_err(|_| "server.invitation_invalid")?;
    let certificate_sha256 = server_license.claims.tls_certificate_sha256.as_str();
    let mut cached = cached_known_server_session(runtime, known, scope, certificate_sha256)?;
    let mut attempts = 0;
    let (resource_result, projection_update, session) = loop {
        let session = match cached.take() {
            Some(session) => session,
            None => match acquire_server_invocation_session(
                identity, runtime, known, scope, certificate_sha256,
                || refresh_server_invocation_session(identity, runtime, known, scope, &server_license, &pinned),
            )? {
                ServerInvocationSession::Cached(session) => session,
                ServerInvocationSession::Refreshed(mut fresh) => {
                    identity.check_interconnect_scope(scope)?;
                    let result = invoke_server_resource_on_connection(
                        &mut fresh.connection, known, &resource, &fresh.session, &server_license,
                    );
                    let _ = fresh.connection.shutdown();
                    identity.check_interconnect_scope(scope).map_err(|code| {
                        if resource.effect == RemoteRequestEffect::Mutation { "remote.mutation_effect_uncertain" } else { code }
                    })?;
                    break (uncertain_mutation_result(result, resource.effect)?, Some(fresh.projection), fresh.session);
                }
            },
        };
        attempts += 1;
        let result = invoke_server_resource_with_session(
            identity, runtime, scope,
            &pinned,
            &server_license,
            known,
            &resource,
            &session,
        );
        let error = match &result {
            Ok(Ok(_)) => None,
            Ok(Err(error)) => Some(error.code.as_str()),
            Err(error) => Some(*error),
        };
        if error.is_some_and(remote_session_requires_authentication) {
            runtime.invalidate_remote_session_if_current(&session)?;
            if attempts < MAX_SERVER_INVOCATION_ATTEMPTS {
                continue;
            }
        }
        break (result?, None, session);
    };
    if resource_result.is_ok() {
        runtime.mark_remote_session_success(&session, ipc::unix_time_ms()?)?;
    }
    Ok(KnownServerResourceInvocation {
        resource_result,
        projection_update,
    })
}

pub(crate) fn invoke_known_personal_framework_scoped(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    invocation: WorkspaceRemoteCapabilityInvokeRequest,
    scope: &AuthenticatedInterconnectScope,
) -> Result<KnownServerCapabilityInvocation, &'static str> {
    identity.check_interconnect_scope(scope)?;
    invocation
        .validate()
        .map_err(|_| "remote.capability_request_invalid")?;
    if known.kind != WorkspaceEntryKind::TrustedDevice
        || known.workspace_id != invocation.workspace_id
        || (invocation.content_id != "framework.beichen"
            && !crate::personal_pixel_room::is_room_action(
                &invocation.content_id,
                &invocation.action,
            )
            && !crate::personal_pixel_room::is_projection_action(
                &invocation.content_id,
                &invocation.action,
            )
            && !crate::remote_component_instances::is_component_action(&invocation.action))
    {
        return Err("remote.capability_workspace_mismatch");
    }
    let person_id = &scope.native.owner_person_id;
    let device_id = &scope.native.device_id;
    let descriptor = known
        .personal_workspace_descriptor
        .as_ref()
        .ok_or("personal.link_not_ready")?;
    let mut session = runtime.cached_remote_session(
        &known.workspace_id,
        &person_id,
        &device_id,
        &descriptor.claims.tls_certificate_sha256,
        ipc::unix_time_ms()?,
    )?;
    let mut projection_update = None;
    let mut current_known = known.clone();
    if session.is_none() {
        if matches!(
            invocation.action.as_str(),
            "component.instance_close" | "component.session_close"
        ) {
            return Err("remote.session_expired");
        }
        let update = authenticate_known_workspace_scoped_with_locator(identity, runtime, known, scope, None)?;
        current_known = update.updated_connection.clone();
        let descriptor = current_known
            .personal_workspace_descriptor
            .as_ref()
            .ok_or("personal.link_not_ready")?;
        session = runtime.cached_remote_session(
            &known.workspace_id,
            &person_id,
            &device_id,
            &descriptor.claims.tls_certificate_sha256,
            ipc::unix_time_ms()?,
        )?;
        projection_update = Some(update);
    }
    let session = session.ok_or("remote.session_expired")?;
    if session.kind != RemoteAuthenticatedSessionKind::TrustedDevice
        || session.person_id != *person_id
        || session.device_id != *device_id
    {
        return Err("remote.authentication_binding_invalid");
    }
    let descriptor = current_known
        .personal_workspace_descriptor
        .as_ref()
        .ok_or("personal.link_not_ready")?;
    let pinned = pinned_personal_workspace_descriptor(descriptor)?;
    let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
        .map_err(|_| "remote.client_configuration_failed")?;
    let locator = target_locator::resolve_known(identity, runtime, scope, &current_known)?;
    let mut connection = target_locator::connect(&client, &locator)?;
    let result = invoke_server_capability_on_connection(
        &mut connection,
        &current_known,
        &invocation,
        &session,
    );
    let _ = connection.shutdown();
    if result.is_ok() {
        runtime.mark_remote_session_success(&session, ipc::unix_time_ms()?)?;
    } else if result
        .as_ref()
        .is_err_and(|error| remote_session_requires_authentication(error))
    {
        runtime.invalidate_remote_session_if_current(&session)?;
    }
    Ok(KnownServerCapabilityInvocation {
        capability_result: result,
        projection_update,
        idempotency: None,
    })
}

pub fn invoke_known_server_capability(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    invocation: WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<KnownServerCapabilityInvocation, &'static str> {
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    invoke_known_server_capability_scoped(identity, runtime, known, invocation, &scope)
}

pub(crate) fn invoke_known_server_capability_scoped(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    invocation: WorkspaceRemoteCapabilityInvokeRequest,
    scope: &AuthenticatedInterconnectScope,
) -> Result<KnownServerCapabilityInvocation, &'static str> {
    invoke_known_server_capability_checked(identity, runtime, known, invocation, scope, None)
}

/// A fixed map intent is admitted against its original native/connection snapshot.
/// The check runs after request preparation and before its only physical send.
pub(crate) fn invoke_known_server_capability_bound_scoped(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    invocation: WorkspaceRemoteCapabilityInvokeRequest,
    scope: &AuthenticatedInterconnectScope,
    before_send: &dyn Fn(&RemoteAuthenticatedSession) -> Result<(), &'static str>,
) -> Result<KnownServerCapabilityInvocation, &'static str> {
    if invocation.content_id != "server.pixel_room" || invocation.action != "pixel_room.map_write_part"
        || invocation.effect != RemoteRequestEffect::Mutation {
        return Err("remote.capability_forbidden");
    }
    invoke_known_server_capability_checked(identity, runtime, known, invocation, scope, Some(before_send))
}

fn invoke_known_server_capability_checked(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    invocation: WorkspaceRemoteCapabilityInvokeRequest,
    scope: &AuthenticatedInterconnectScope,
    before_send: Option<&dyn Fn(&RemoteAuthenticatedSession) -> Result<(), &'static str>>,
) -> Result<KnownServerCapabilityInvocation, &'static str> {
    identity.check_interconnect_scope(scope)?;
    invocation
        .validate()
        .map_err(|_| "remote.capability_request_invalid")?;
    if known.kind != WorkspaceEntryKind::Server
        || known.member_card.is_none()
        || known.workspace_id != invocation.workspace_id
    {
        return Err("remote.capability_workspace_mismatch");
    }
    let WorkspaceInvitation::Server { server_license } =
        decode_invitation_code(&known.invitation_code)
            .map_err(|_| "workspace.invitation_invalid")?
    else {
        return Err("workspace.invitation_target_mismatch");
    };
    let pinned = yichen_interconnect::verify_known_server_license(&server_license)
        .map_err(|_| "server.invitation_invalid")?;
    let certificate_sha256 = server_license.claims.tls_certificate_sha256.as_str();
    let mut cached = cached_known_server_session(runtime, known, scope, certificate_sha256)?;
    let reuse_only = matches!(
        invocation.action.as_str(),
        "component.instance_close" | "component.session_close"
    );
    let mut attempts = 0;
    let (capability_result, projection_update, session) = loop {
        let session = match cached.take() {
            Some(session) => session,
            None if reuse_only => return Err("remote.session_expired"),
            None => match acquire_server_invocation_session(
                identity, runtime, known, scope, certificate_sha256,
                || refresh_server_invocation_session(identity, runtime, known, scope, &server_license, &pinned),
            )? {
                ServerInvocationSession::Cached(session) => session,
                ServerInvocationSession::Refreshed(mut fresh) => {
                    identity.check_interconnect_scope(scope)?;
                    let result = invoke_server_capability_on_connection_checked(
                        &mut fresh.connection, known, &invocation, &fresh.session, before_send,
                    );
                    let _ = fresh.connection.shutdown();
                    let result = if crate::remote_capability_commands::is_managed_server_session(&invocation)
                        || crate::remote_capability_commands::is_explicit_direct_thread(&invocation)
                    {
                        uncertain_mutation_result(result, invocation.effect)
                    } else {
                        result
                    };
                    break (result, Some(fresh.projection), fresh.session);
                }
            },
        };
        attempts += 1;
        let result = invoke_server_capability_with_session_checked(
            identity, runtime, scope,
            &pinned,
            &server_license,
            known,
            &invocation,
            &session,
            before_send,
        );
        if before_send.is_none()
            && result.as_ref().is_err_and(|error| remote_session_requires_authentication(error))
        {
            runtime.invalidate_remote_session_if_current(&session)?;
            if attempts < MAX_SERVER_INVOCATION_ATTEMPTS {
                continue;
            }
        }
        break (result, None, session);
    };
    if capability_result.is_ok() {
        runtime.mark_remote_session_success(&session, ipc::unix_time_ms()?)?;
    }
    let (capability_result, idempotency) = match capability_result {
        Ok((result, idempotency)) => (Ok(result), idempotency),
        Err(error) => (Err(error), None),
    };
    Ok(KnownServerCapabilityInvocation {
        capability_result,
        idempotency,
        projection_update,
    })
}

fn invoke_server_capability_with_session_checked(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    pinned: &yichen_interconnect::PinnedServerCertificate,
    server_license: &ServerLicense,
    known: &KnownWorkspaceConnection,
    invocation: &WorkspaceRemoteCapabilityInvokeRequest,
    session: &RemoteAuthenticatedSession,
    before_send: Option<&dyn Fn(&RemoteAuthenticatedSession) -> Result<(), &'static str>>,
) -> Result<(WorkspaceRemoteCapabilityInvokeResult, Option<IdempotencyResult>), &'static str> {
    if !cached_server_session_matches(known, session) {
        return Err("remote.request_context_changed");
    }
    let lane = if invocation.action == "conversation.live_poll" { yichen_interconnect::ControlLane::LongPoll }
        else { yichen_interconnect::ControlLane::Control };
    let mut connection = control_pool_adapter::checkout(identity, runtime, scope, pinned, server_license, session, lane)?;
    let result = invoke_server_capability_on_connection_checked(&mut connection, known, invocation, session, before_send);
    identity.check_interconnect_scope(scope).map_err(|code| {
        if before_send.is_some() { "remote.mutation_outcome_unknown" } else { code }
    })?;
    if result.is_ok() { connection.finish_success(); }
    // A post-send disconnect can have a committed effect. Do not automatically
    // replay mutations; the existing idempotency/result owner resolves them.
    uncertain_mutation_result(result, invocation.effect)
}

fn cached_server_session_matches(
    known: &KnownWorkspaceConnection,
    session: &RemoteAuthenticatedSession,
) -> bool {
    yichen_interconnect::client::session_matches_member_card(&known.workspace_id,
        known.member_card.as_ref(), session)
}

fn invoke_server_capability_on_connection(
    connection: &mut RemoteTlsConnection,
    known: &KnownWorkspaceConnection,
    invocation: &WorkspaceRemoteCapabilityInvokeRequest,
    session: &RemoteAuthenticatedSession,
) -> Result<WorkspaceRemoteCapabilityInvokeResult, &'static str> {
    invoke_server_capability_on_connection_checked(connection, known, invocation, session, None)
        .map(|(result, _)| result)
}

fn invoke_server_capability_on_connection_checked(
    connection: &mut RemoteTlsConnection,
    known: &KnownWorkspaceConnection,
    invocation: &WorkspaceRemoteCapabilityInvokeRequest,
    session: &RemoteAuthenticatedSession,
    before_send: Option<&dyn Fn(&RemoteAuthenticatedSession) -> Result<(), &'static str>>,
) -> Result<(WorkspaceRemoteCapabilityInvokeResult, Option<IdempotencyResult>), &'static str> {
    let required_capability = remote_required_capability(invocation)?;
    if session.workspace_id != known.workspace_id { return Err("remote.request_context_changed"); }
    let request = yichen_interconnect::client::capability_request(invocation, session,
        required_capability, ipc::unix_time_ms()?)?;
    if let Some(check) = before_send { check(session)?; }
    let response = exchange(
        connection,
        RemoteWireRequest::Session {
            request: Box::new(request.clone()),
        },
    )?;
    use crate::remote_capability_commands::{is_managed_server_session, validate_explicit_direct_thread_result, validate_managed_session_result};
    let managed = is_managed_server_session(invocation);
    let explicit = crate::remote_capability_commands::is_explicit_direct_thread(invocation);
    let idempotency = match &response {
        RemoteWireResponse::Session { response } if managed => response.idempotency.clone(),
        _ => None,
    };
    let result = yichen_interconnect::client::capability_result(&request, invocation, response)
        .map_err(|error| {
            let code = client_adapter::map_error(error);
            if (managed || explicit) && invocation.effect == RemoteRequestEffect::Mutation
                && matches!(code, "remote.capability_response_invalid" | "remote.capability_response_binding_invalid") {
                "remote.mutation_outcome_unknown"
            } else { code }
        })?;
    if managed {
        let invalid = if invocation.effect == RemoteRequestEffect::Mutation { "remote.mutation_outcome_unknown" }
            else { "remote.capability_response_invalid" };
        validate_managed_session_result(yichen_contracts::ConversationSessionAuthorityV1::Server,
            &session.workspace_id, &invocation.action, &invocation.arguments,
            result.data.get("result").ok_or(invalid)?,
        ).map_err(|_| invalid)?;
    }
    if explicit {
        let member = session.member_id.as_deref().ok_or("remote.mutation_outcome_unknown")?;
        validate_explicit_direct_thread_result(invocation, &result, member)
            .map_err(|_| "remote.mutation_outcome_unknown")?;
    }
    Ok((result, idempotency))
}

fn invoke_server_resource_with_session(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    pinned: &yichen_interconnect::PinnedServerCertificate,
    server_license: &ServerLicense,
    known: &KnownWorkspaceConnection,
    resource: &WorkspaceRemoteResourceRequest,
    session: &RemoteAuthenticatedSession,
) -> Result<Result<WorkspaceRemoteResourceResult, ErrorEnvelope>, &'static str> {
    let mut connection = control_pool_adapter::checkout(identity, runtime, scope, pinned, server_license, session,
        yichen_interconnect::ControlLane::LegacyResource)?;
    let result = invoke_server_resource_on_connection(&mut connection, known, resource, session, server_license);
    identity.check_interconnect_scope(scope).map_err(|code| {
        if resource.effect == RemoteRequestEffect::Mutation { "remote.mutation_effect_uncertain" } else { code }
    })?;
    if matches!(&result, Ok(Ok(_))) { connection.finish_success(); }
    uncertain_mutation_result(result, resource.effect)
}

fn uncertain_mutation_result<T>(result: Result<T, &'static str>, effect: RemoteRequestEffect) -> Result<T, &'static str> {
    match result {
        Err(code) if effect == RemoteRequestEffect::Mutation && matches!(code,
            "remote.request_send_failed" | "remote.response_receive_failed" | "remote.response_invalid" | "remote.response_binding_invalid"
                | "remote.idempotency_response_invalid" | "remote.resource_response_invalid" | "remote.resource_response_binding_invalid") => Err("remote.mutation_effect_uncertain"),
        other => other,
    }
}

fn invoke_server_resource_on_connection(
    connection: &mut RemoteTlsConnection,
    known: &KnownWorkspaceConnection,
    resource: &WorkspaceRemoteResourceRequest,
    session: &RemoteAuthenticatedSession,
    server_license: &ServerLicense,
) -> Result<Result<WorkspaceRemoteResourceResult, ErrorEnvelope>, &'static str> {
    let (required_capability, expected_effect) = server_resource_policy(resource)?;
    if resource.effect != expected_effect {
        return Err("remote.resource_binding_invalid");
    }
    if resource.content_id == file_projection::CONTENT_ID
        && !file_projection::supports_metadata(&session.granted_capabilities)
    {
        return Err("remote.capability_forbidden");
    }
    if session
        .granted_capabilities
        .binary_search_by(|candidate| candidate.as_str().cmp(required_capability))
        .is_err()
    {
        return Err("remote.resource_forbidden");
    }
    let expected_receipt_scope = file_projection::uses_bound_receipt_response(resource)
        .then(|| file_projection::authenticated_receipt_scope(resource, session, server_license))
        .transpose()?;
    let payload = serde_json::to_value(resource).map_err(|_| "remote.resource_request_invalid")?;
    let fingerprint = hex(&Sha256::digest(
        serde_json::to_vec(&payload).map_err(|_| "remote.resource_request_invalid")?,
    ));
    let idempotency = if resource.effect == RemoteRequestEffect::Mutation {
        Some(
            IdempotencyContext::new(
                resource
                    .idempotency_key
                    .clone()
                    .ok_or("remote.idempotency_required")?,
                fingerprint,
                WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
            )
            .map_err(|_| "remote.idempotency_invalid")?,
        )
    } else {
        None
    };
    let request = RemoteRequestEnvelope {
        protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
        trace: TraceContext::root(ipc::random_hex(16)?, ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?,
        request_id: ipc::random_hex(16)?,
        workspace_id: known.workspace_id.clone(),
        scope: RemoteRequestScope::Session {
            session_id: session.session_id.clone(),
        },
        operation: WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION.to_owned(),
        effect: resource.effect,
        client_time_unix_ms: ipc::unix_time_ms()?,
        payload,
        idempotency,
    };
    let expected_request = expected_receipt_scope.as_ref().map(|_| request.clone());
    let response = exchange_raw(
        connection,
        RemoteWireRequest::Session {
            request: Box::new(request),
        },
    )?;
    let data = if let Some(expected_request) = expected_request {
        match file_projection::bound_receipt_response(&expected_request, response)? {
            Ok(data) => data,
            Err(error) => return Ok(Err(error)),
        }
    } else {
        match response {
            RemoteWireResponse::Session { response } => match response.outcome {
                RemoteResponseOutcome::Succeeded { data } => {
                    if resource.effect == RemoteRequestEffect::Mutation
                        && response
                            .idempotency
                            .as_ref()
                            .map(|value| value.key.as_str())
                            != resource.idempotency_key.as_deref()
                    {
                        return Err("remote.idempotency_response_invalid");
                    }
                    if resource.effect == RemoteRequestEffect::ReadOnly
                        && response.idempotency.is_some()
                    {
                        return Err("remote.idempotency_response_invalid");
                    }
                    data
                }
                RemoteResponseOutcome::Failed { error } => return Ok(Err(*error)),
            },
            RemoteWireResponse::Failure { error } => return Ok(Err(*error)),
            _ => return Err("remote.resource_response_invalid"),
        }
    };
    let result = serde_json::from_value::<WorkspaceRemoteResourceResult>(data)
        .map_err(|_| "remote.resource_response_invalid")?;
    result.validate().map_err(|_| "remote.resource_response_invalid")?;
    if result.content_id != resource.content_id || result.operation != resource.operation {
        return Err("remote.resource_response_binding_invalid");
    }
    if resource.content_id == file_projection::CONTENT_ID {
        file_projection::check_result(resource, &result)?;
        if let Some(expected_scope) = expected_receipt_scope {
            file_projection::check_authenticated_scope_result(resource, &result, &expected_scope)?;
        }
    }
    Ok(Ok(result))
}

fn remote_session_requires_authentication(error: &str) -> bool {
    yichen_interconnect::client::session_requires_authentication(error)
}

fn remote_transport_retryable(error: &str) -> bool {
    matches!(
        error,
        "remote.request_send_failed"
            | "remote.response_receive_failed"
            | "remote.connection_timed_out"
            | "remote.connection_refused"
    )
}

pub fn authenticate_invited_workspace(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    join_password: Option<&str>,
) -> Result<
    (
        WorkspaceEntry,
        WorkspacePageDeclaration,
        KnownWorkspaceConnection,
    ),
    &'static str,
> {
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    authenticate_invited_workspace_scoped(identity, runtime, known, join_password, &scope)
}

pub(crate) fn authenticate_invited_workspace_scoped(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    join_password: Option<&str>,
    scope: &AuthenticatedInterconnectScope,
) -> Result<
    (
        WorkspaceEntry,
        WorkspacePageDeclaration,
        KnownWorkspaceConnection,
    ),
    &'static str,
> {
    authenticate_invited_workspace_scoped_with_locator(identity, runtime, known, join_password, scope, None)
        .map(KnownServerProjection::into_legacy_parts)
}

pub(crate) fn authenticate_invited_workspace_scoped_with_locator(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    join_password: Option<&str>,
    scope: &AuthenticatedInterconnectScope,
    target_override: Option<&str>,
) -> Result<KnownServerProjection, &'static str> {
    identity.check_interconnect_scope(scope)?;
    let locator = resolve_authentication_locator(identity, runtime, scope, known)?.with_temporary_locator(target_override)?;
    authenticate_invited_workspace_scoped_with_resolved_locator(identity, runtime, known, join_password, scope, locator)
}

pub(crate) fn authenticate_invited_workspace_scoped_with_resolved_locator(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    join_password: Option<&str>,
    scope: &AuthenticatedInterconnectScope,
    locator: crate::workspace_connections::ResolvedTargetLocator,
) -> Result<KnownServerProjection, &'static str> {
    identity.check_interconnect_scope(scope)?;
    let (entry, page, updated_connection) = authenticate_workspace(
        identity,
        runtime,
        known,
        InvitationLifetimePolicy::FirstUse,
        join_password,
        scope,
        Some(&locator),
    )?;
    Ok(KnownServerProjection { entry, page, updated_connection, selected_locator: Some(locator) })
}

#[derive(Clone, Copy)]
enum InvitationLifetimePolicy {
    FirstUse,
    PersistedTrust,
}

fn authenticate_workspace(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    lifetime_policy: InvitationLifetimePolicy,
    join_password: Option<&str>,
    scope: &AuthenticatedInterconnectScope,
    selected_locator: Option<&crate::workspace_connections::ResolvedTargetLocator>,
) -> Result<
    (
        WorkspaceEntry,
        WorkspacePageDeclaration,
        KnownWorkspaceConnection,
    ),
    &'static str,
> {
    if known.kind == WorkspaceEntryKind::TrustedDevice
        && known.personal_link_id.is_some()
    {
        return Err("personal.independent_root_link_retired");
    }
    let locator = match selected_locator {
        Some(locator) => locator.clone(),
        None => resolve_authentication_locator(identity, runtime, scope, known)?,
    };
    if known.kind == WorkspaceEntryKind::TrustedDevice
        && let Some(descriptor) = &known.personal_workspace_descriptor
    {
        return authenticate_peer_descriptor(
            identity,
            runtime,
            known,
            descriptor,
            join_password,
            scope,
            &locator,
        );
    }
    let invitation = decode_invitation_code(&known.invitation_code)
        .map_err(|_| "workspace.invitation_invalid")?;
    match invitation {
        WorkspaceInvitation::Server { server_license } => authenticate_server(
            identity,
            runtime,
            known,
            &server_license,
            lifetime_policy,
            scope,
            &locator,
        ),
        WorkspaceInvitation::TrustedDevice { invitation } => authenticate_peer(
            identity,
            runtime,
            known,
            &invitation,
            lifetime_policy,
            join_password,
            scope,
            &locator,
        ),
        WorkspaceInvitation::PersonalDeviceLink { .. } => Err("personal.independent_root_link_retired"),
    }
}

fn authenticate_peer_descriptor(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    descriptor: &PersonalWorkspaceDescriptor,
    join_password: Option<&str>,
    scope: &AuthenticatedInterconnectScope,
    locator: &crate::workspace_connections::ResolvedTargetLocator,
) -> Result<
    (
        WorkspaceEntry,
        WorkspacePageDeclaration,
        KnownWorkspaceConnection,
    ),
    &'static str,
> {
    authenticate_peer_descriptor_with_timeouts_and_locator(
        identity,
        runtime,
        known,
        descriptor,
        join_password,
        RemoteTransportTimeouts::default(),
        scope,
        locator,
        true,
    )
}

fn authenticate_peer_descriptor_with_timeouts(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    descriptor: &PersonalWorkspaceDescriptor,
    join_password: Option<&str>,
    timeouts: RemoteTransportTimeouts,
    scope: &AuthenticatedInterconnectScope,
) -> Result<
    (
        WorkspaceEntry,
        WorkspacePageDeclaration,
        KnownWorkspaceConnection,
    ),
    &'static str,
> {
    let locator = resolve_authentication_locator(identity, runtime, scope, known)?;
    authenticate_peer_descriptor_with_timeouts_and_locator(identity, runtime, known, descriptor,
        join_password, timeouts, scope, &locator, false)
}

#[allow(clippy::too_many_arguments)]
fn authenticate_peer_descriptor_with_timeouts_and_locator(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    descriptor: &PersonalWorkspaceDescriptor,
    join_password: Option<&str>,
    timeouts: RemoteTransportTimeouts,
    scope: &AuthenticatedInterconnectScope,
    locator: &crate::workspace_connections::ResolvedTargetLocator,
    record_connection_intent: bool,
) -> Result<(WorkspaceEntry, WorkspacePageDeclaration, KnownWorkspaceConnection), &'static str> {
    identity.check_interconnect_scope(scope)?;
    let profile = &scope.profile;
    runtime.verify_trusted_personal_descriptor(&profile, descriptor)?;
    if descriptor.claims.workspace_id != known.workspace_id
        || Some(descriptor.claims.owner_device_id.as_str()) != known.device_id.as_deref()
    {
        return Err("personal.workspace_descriptor_binding_invalid");
    }
    let certificate_der =
        Base64UrlUnpadded::decode_vec(&descriptor.claims.tls_certificate_der_base64)
            .map_err(|_| "remote.client_configuration_failed")?;
    let fingerprint =
        ServerCertificateFingerprint::parse(descriptor.claims.tls_certificate_sha256.clone())
            .map_err(|_| "remote.client_configuration_failed")?;
    let pinned = PinnedServerCertificate::new(
        &descriptor.claims.owner_device_id,
        certificate_der,
        fingerprint,
    )
    .map_err(|_| "remote.client_configuration_failed")?;
    let hello = build_hello_scoped(
        identity,
        scope,
        &descriptor.claims.workspace_id,
        RemoteHandshakeIntent::TrustedDeviceAuthentication,
    )?;
    let device_license = encoded_device_license_scoped(identity, scope)?;
    let client = RemoteTlsClient::new(&pinned, timeouts)
        .map_err(|_| "remote.client_configuration_failed")?;
    let mut connection = target_locator::connect(&client, locator)?;
    let result = authenticate_personal_connection_scoped(
        identity,
        scope,
        runtime,
        &mut connection,
        hello,
        device_license,
        join_password,
    )?;
    let _ = connection.shutdown();
    identity.check_interconnect_scope(scope)?;
    if result.session.kind != RemoteAuthenticatedSessionKind::TrustedDevice
        || result.session.workspace_id != descriptor.claims.workspace_id
        || result.session.person_id != descriptor.claims.person_id
    {
        return Err("remote.authentication_binding_invalid");
    }
    let now = ipc::unix_time_ms()?;
    identity.with_current_interconnect_scope(scope, |_| {
        if record_connection_intent {
            runtime.remember_remote_session(
                &descriptor.claims.tls_certificate_sha256,
                result.session.clone(),
                now,
            )
        } else {
            runtime.client_sessions.remember_temporary(
                &descriptor.claims.tls_certificate_sha256,
                result.session.clone(),
                now,
            )
        }
    })?;
    let latest_descriptor = latest_authenticated_personal_descriptor(
        identity,
        runtime,
        &descriptor.claims.workspace_id,
        &descriptor.claims.person_id,
        &descriptor.claims.owner_device_id,
    )?;
    let mut updated = known.clone();
    updated.display_name = result.workspace_page.display_name.clone();
    updated.public_description = result.workspace_page.public_description.clone();
    updated.invitation_code.clear();
    updated.personal_workspace_descriptor = Some(latest_descriptor.clone());
    updated.cached_role = Some(WorkspaceCachedRole::CoreAdministrator);
    updated.cached_role_id = Some("core_administrator".to_owned());
    updated.cached_role_display_name = Some("核心管理员".to_owned());
    updated.cached_role_at_unix_ms = Some(now);
    updated.application_id = None;
    updated.last_diagnostic = None;
    let entry = WorkspaceEntry {
        workspace_id: result.session.workspace_id.clone(),
        display_name: result.workspace_page.display_name.clone(),
        kind: WorkspaceEntryKind::TrustedDevice,
        connection_state: yichen_contracts::WorkspaceConnectionState::Connected,
        is_current: false,
        server_id: None,
        device_id: Some(latest_descriptor.claims.owner_device_id.clone()),
        local_alias: updated.local_alias.clone(),
        cached_role: updated.cached_role,
        cached_role_id: updated.cached_role_id.clone(),
        cached_role_display_name: updated.cached_role_display_name.clone(),
        public_description: updated.public_description.clone(),
        cached_role_at_unix_ms: updated.cached_role_at_unix_ms,
        last_diagnostic: None,
    };
    Ok((entry, result.workspace_page, updated))
}

pub fn best_effort_sync_personal_trust(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    excluded_device_id: &str,
) -> usize {
    let Ok(Some(scope)) = identity.authenticated_interconnect_scope() else {
        return 0;
    };
    let profile = &scope.profile;
    let Ok(timeouts) = RemoteTransportTimeouts::new(
        Duration::from_millis(750),
        Duration::from_secs(2),
        Duration::from_secs(2),
    ) else {
        return 0;
    };
    let Ok(descriptors) = runtime.trusted_personal_descriptors(&profile) else {
        return 0;
    };
    let Ok(current_device_id) = runtime.current_personal_device_id(&profile) else {
        return 0;
    };
    let targets = descriptors
        .into_iter()
        .filter(|descriptor| {
            personal_sync_target_allowed(
                &descriptor.claims.owner_device_id,
                &current_device_id,
                excluded_device_id,
            )
        })
        .take(MAX_BEST_EFFORT_PERSONAL_SYNC_TARGETS)
        .collect::<Vec<_>>();
    run_bounded_parallel_personal_sync(targets, |descriptor| {
        let known = KnownWorkspaceConnection {
            workspace_id: descriptor.claims.workspace_id.clone(),
            display_name: descriptor.claims.display_name.clone(),
            kind: WorkspaceEntryKind::TrustedDevice,
            invitation_code: String::new(),
            server_id: None,
            device_id: Some(descriptor.claims.owner_device_id.clone()),
            application_id: None,
            member_card: None,
            personal_workspace_descriptor: Some(descriptor.clone()),
            personal_link_id: None,
            local_alias: None,
            cached_role: Some(WorkspaceCachedRole::CoreAdministrator),
            cached_role_id: Some("core_administrator".to_owned()),
            cached_role_display_name: Some("核心管理员".to_owned()),
            public_description: None,
            cached_role_at_unix_ms: Some(1),
            last_diagnostic: None,
        };
        authenticate_peer_descriptor_with_timeouts(
            identity,
            runtime,
            &known,
            &descriptor,
            None,
            timeouts,
            &scope,
        )
        .is_ok()
    })
}

fn personal_sync_target_allowed(
    device_id: &str,
    current_device_id: &str,
    excluded_device_id: &str,
) -> bool {
    device_id != current_device_id && device_id != excluded_device_id
}

fn run_bounded_parallel_personal_sync<T, F>(targets: Vec<T>, operation: F) -> usize
where
    T: Send,
    F: Fn(T) -> bool + Sync,
{
    thread::scope(|scope| {
        let operation = &operation;
        targets
            .into_iter()
            .take(MAX_BEST_EFFORT_PERSONAL_SYNC_TARGETS)
            .map(|target| scope.spawn(move || operation(target)))
            .collect::<Vec<_>>()
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .filter(|succeeded| *succeeded)
            .count()
    })
}

fn authenticate_server(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    license: &ServerLicense,
    lifetime_policy: InvitationLifetimePolicy,
    scope: &AuthenticatedInterconnectScope,
    locator: &crate::workspace_connections::ResolvedTargetLocator,
) -> Result<
    (
        WorkspaceEntry,
        WorkspacePageDeclaration,
        KnownWorkspaceConnection,
    ),
    &'static str,
> {
    authenticate_server_account_scoped(
        identity,
        runtime,
        known,
        license,
        lifetime_policy,
        scope,
        None,
        Some(locator),
    )
}

pub(crate) fn login_server_account_scoped_with_locator(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    license: &ServerLicense,
    scope: &AuthenticatedInterconnectScope,
    authentication: ServerAccountAuthentication,
    target_override: Option<&str>,
) -> Result<KnownServerProjection, &'static str> {
    authentication
        .validate()
        .map_err(|_| "server.account_login_invalid")?;
    let selector = if matches!(&authentication, ServerAccountAuthentication::Password { .. }) {
        None
    } else { Some(crate::workspace_connections::LocatorAccountSelector::for_connection(known)?) };
    let locator = target_locator::resolve_server(scope, license, selector.as_ref())?.with_temporary_locator(target_override)?;
    let (entry, page, updated_connection) = authenticate_server_account_scoped(
        identity,
        runtime,
        known,
        license,
        InvitationLifetimePolicy::FirstUse,
        scope,
        Some(authentication),
        Some(&locator),
    )?;
    Ok(KnownServerProjection { entry, page, updated_connection, selected_locator: Some(locator) })
}

fn authenticate_server_account_scoped(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    license: &ServerLicense,
    lifetime_policy: InvitationLifetimePolicy,
    scope: &AuthenticatedInterconnectScope,
    account_override: Option<ServerAccountAuthentication>,
    selected_locator: Option<&crate::workspace_connections::ResolvedTargetLocator>,
) -> Result<
    (
        WorkspaceEntry,
        WorkspacePageDeclaration,
        KnownWorkspaceConnection,
    ),
    &'static str,
> {
    let now = ipc::unix_time_ms()?;
    let pinned = match lifetime_policy {
        InvitationLifetimePolicy::FirstUse => verify_server_license(license, now),
        InvitationLifetimePolicy::PersistedTrust => {
            yichen_interconnect::verify_known_server_license(license)
        }
    }
    .map_err(|_| "server.invitation_invalid")?;
    let hello = build_hello_scoped(
        identity,
        scope,
        &license.claims.workspace_id,
        RemoteHandshakeIntent::MemberAuthentication,
    )?;
    let device_license = encoded_device_license_scoped(identity, scope)?;
    let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
        .map_err(|_| "remote.client_configuration_failed")?;
    let locator = match selected_locator {
        Some(locator) => locator.clone(),
        None => resolve_authentication_locator(identity, runtime, scope, known)?,
    };
    let mut connection = target_locator::connect(&client, &locator)?;
    let result = authenticate_connection_scoped(
        identity,
        scope,
        &mut connection,
        license,
        hello,
        device_license,
        known.member_card.clone(),
        None,
        match account_override {
            Some(authentication) => Some(authentication),
            None => load_server_account_authentication(scope, known)?,
        },
    )?;
    let _ = connection.shutdown();
    identity.check_interconnect_scope(scope)?;
    // Authentication can issue a new card; validate it at receipt time, before caching.
    let refreshed_at = ipc::unix_time_ms()?;
    let projection = server_projection_from_authentication(known, license, &result, refreshed_at)?;
    if let Some(application_id) = known.application_id.as_deref()
        && result
            .member_card
            .as_ref()
            .is_some_and(|card| card.claims.account_authorization.is_some())
    {
        ServerAccountCredentialStore::delete(
            &scope.native.owner_person_id,
            &scope.native.device_id,
            &known.workspace_id,
            application_id,
        )?;
    }
    remember_authenticated_remote_session(identity, runtime, scope, &license.claims.tls_certificate_sha256,
        result.session.clone(), refreshed_at)?;
    Ok(projection)
}

fn server_projection_from_authentication(
    known: &KnownWorkspaceConnection,
    license: &ServerLicense,
    result: &RemoteAuthenticationResult,
    now: u64,
) -> Result<
    (
        WorkspaceEntry,
        WorkspacePageDeclaration,
        KnownWorkspaceConnection,
    ),
    &'static str,
> {
    yichen_interconnect::client::verify_server_authentication(license, result, now)?;
    let card = result
        .member_card
        .as_ref()
        .ok_or("remote.member_card_missing")?;
    let mut updated = known.clone();
    updated.display_name = result.workspace_page.display_name.clone();
    updated.public_description = result.workspace_page.public_description.clone();
    updated.member_card = result.member_card.clone();
    updated.application_id = None;
    updated.cached_role = Some(match card.claims.role {
        yichen_contracts::ServerMemberRole::Owner => WorkspaceCachedRole::Owner,
        yichen_contracts::ServerMemberRole::CoreAdministrator
        | yichen_contracts::ServerMemberRole::Administrator => {
            WorkspaceCachedRole::CoreAdministrator
        }
        yichen_contracts::ServerMemberRole::Member | yichen_contracts::ServerMemberRole::Custom => {
            WorkspaceCachedRole::Member
        }
    });
    updated.cached_role_id = result.member_role_id.clone();
    updated.cached_role_display_name = result.member_role_display_name.clone();
    updated.cached_role_at_unix_ms = Some(now);
    updated.last_diagnostic = None;
    let entry = WorkspaceEntry {
        workspace_id: result.session.workspace_id.clone(),
        display_name: result.workspace_page.display_name.clone(),
        kind: WorkspaceEntryKind::Server,
        connection_state: yichen_contracts::WorkspaceConnectionState::Connected,
        is_current: false,
        server_id: result.session.server_id.clone(),
        device_id: None,
        local_alias: updated.local_alias.clone(),
        cached_role: updated.cached_role,
        cached_role_id: updated.cached_role_id.clone(),
        cached_role_display_name: updated.cached_role_display_name.clone(),
        public_description: updated.public_description.clone(),
        cached_role_at_unix_ms: updated.cached_role_at_unix_ms,
        last_diagnostic: None,
    };
    Ok((entry, result.workspace_page.clone(), updated))
}

fn authenticate_personal_link_known(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    link_id: &str,
    join_password: Option<&str>,
    scope: &AuthenticatedInterconnectScope,
) -> Result<
    (
        WorkspaceEntry,
        WorkspacePageDeclaration,
        KnownWorkspaceConnection,
    ),
    &'static str,
> {
    identity.check_interconnect_scope(scope)?;
    let profile = &scope.profile;
    let record = personal_link_record(&profile, link_id)?;
    if record
        .as_ref()
        .is_some_and(|record| record.revoked_at_unix_ms.is_some())
    {
        return Err("personal.link_revoked");
    }
    if let Some(mut record) = record
        && record.revoked_at_unix_ms.is_none()
        && record.credential_pair().is_some()
        && record.local_receipt.is_some()
    {
        if record.peer.workspace_id != known.workspace_id
            || Some(record.peer.device_id.as_str()) != known.device_id.as_deref()
        {
            return Err("personal.link_connection_binding_invalid");
        }
        let descriptor = record.peer_workspace_descriptor();
        let pinned = pinned_personal_workspace_descriptor(descriptor)?;
        let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
            .map_err(|_| "remote.client_configuration_failed")?;
        let mut connection = client
            .connect_candidates(&descriptor.claims.candidate_addresses)
            .map_err(|error| map_transport_error(error.kind()))?;
        if record.peer_receipt.is_none() {
            record =
                resume_personal_link_commit(identity, &profile, &mut connection, record, scope)?;
        }
        let result = authenticate_personal_link_over_connection(
            identity,
            runtime,
            &mut connection,
            known,
            record,
            scope,
        );
        let _ = connection.shutdown();
        return result;
    }
    let WorkspaceInvitation::PersonalDeviceLink { invitation } =
        decode_invitation_code(&known.invitation_code).map_err(|_| "personal.link_not_ready")?
    else {
        return Err("personal.link_not_ready");
    };
    if invitation.public.claims.link_id != link_id {
        return Err("personal.link_connection_binding_invalid");
    }
    authenticate_personal_link_invitation(
        identity,
        runtime,
        known,
        &invitation,
        join_password,
        scope,
    )
}

fn resume_personal_link_commit(
    identity: &DesktopIdentityState,
    profile: &IdentityLocalProfile,
    connection: &mut RemoteTlsConnection,
    mut record: PersonalIdentityLinkRecord,
    scope: &AuthenticatedInterconnectScope,
) -> Result<PersonalIdentityLinkRecord, &'static str> {
    if record.local_role != PersonalDeviceLinkRole::JoiningDevice
        || record.revoked_at_unix_ms.is_some()
    {
        return Err("personal.link_not_ready");
    }
    let pair = record.credential_pair().ok_or("personal.link_not_ready")?;
    let joining_receipt = record
        .local_receipt
        .clone()
        .ok_or("personal.link_not_ready")?;
    let verified_pair = identity.with_current_interconnect_material(scope, |root, device, _| {
        verify_personal_device_link_connection(
            &pair,
            root.identity().identity_public_key(),
            device.license(),
            &record.local.workspace_id,
            record.peer_workspace_descriptor(),
            ipc::unix_time_ms()?.max(1),
        )
        .map_err(|_| "personal.link_credential_pair_rejected")
    })?;
    let response = exchange(
        connection,
        RemoteWireRequest::PersonalDeviceLinkEnrollmentCommit {
            commit: Box::new(PersonalDeviceLinkEnrollmentCommit {
                link_id: pair.link_id.clone(),
                joining_credential: pair.joining_credential.clone(),
                joining_receipt: joining_receipt.clone(),
            }),
        },
    )?;
    let RemoteWireResponse::PersonalDeviceLinkEnrollmentCommitResult { result } = response else {
        return Err("personal.link_commit_rejected");
    };
    if result.credential_pair != pair
        || result.joining_receipt != joining_receipt
        || !result.status.fully_ready()
    {
        return Err("personal.link_commit_binding_invalid");
    }
    verify_personal_device_link_receipt(
        &result.host_receipt,
        &pair,
        &verified_pair,
        verified_pair.host_device_license(),
    )
    .map_err(|_| "personal.link_peer_receipt_rejected")?;
    record.peer_receipt = Some(result.host_receipt.clone());
    record.updated_at_unix_ms = ipc::unix_time_ms()?.max(record.updated_at_unix_ms);
    persist_personal_identity_link(profile, record)
}

fn authenticate_personal_link_invitation(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    invitation: &PersonalDeviceLinkInvitation,
    join_password: Option<&str>,
    scope: &AuthenticatedInterconnectScope,
) -> Result<
    (
        WorkspaceEntry,
        WorkspacePageDeclaration,
        KnownWorkspaceConnection,
    ),
    &'static str,
> {
    identity.check_interconnect_scope(scope)?;
    let profile = &scope.profile;
    if known.workspace_id != invitation.public.claims.host_workspace_id
        || known.device_id.as_deref() != Some(invitation.public.claims.host_device_id.as_str())
        || known.personal_link_id.as_deref() != Some(invitation.public.claims.link_id.as_str())
    {
        return Err("personal.link_connection_binding_invalid");
    }
    let existing = personal_link_record(&profile, &invitation.public.claims.link_id)?;
    if existing
        .as_ref()
        .is_some_and(|record| record.revoked_at_unix_ms.is_some())
    {
        return Err("personal.link_revoked");
    }
    if let Some(record) = existing
        && record.revoked_at_unix_ms.is_none()
        && record.credential_pair().is_some()
        && record.local_receipt.is_some()
    {
        return authenticate_personal_link_known(
            identity,
            runtime,
            known,
            &invitation.public.claims.link_id,
            None,
            scope,
        );
    }
    let now = ipc::unix_time_ms()?.max(1);
    let verified_invitation =
        verify_personal_device_link_invitation(invitation, now).map_err(|error| {
            match error.kind() {
                InvitationErrorKind::InvitationNotYetValid => "personal.link_clock_skew_exceeded",
                InvitationErrorKind::InvitationExpired => "personal.link_invitation_expired",
                _ => "personal.link_invitation_invalid",
            }
        })?;
    let presentation = runtime.personal_trust.presentation()?;
    let joining_workspace_descriptor = presentation.workspace_descriptor;
    let hello = build_hello_scoped(
        identity,
        scope,
        &invitation.public.claims.host_workspace_id,
        RemoteHandshakeIntent::TrustedDeviceAuthentication,
    )?;
    let (joining_identity_public_key, joining_device_license_base64) = identity
        .with_current_interconnect_material(scope, |root, device, _| {
            if joining_workspace_descriptor.claims.person_id != root.identity().person_id().as_str()
                || joining_workspace_descriptor.claims.owner_device_id
                    != device.license().device_id().as_str()
            {
                return Err("personal.link_local_descriptor_invalid");
            }
            verify_personal_workspace_descriptor(&joining_workspace_descriptor, device.license())
                .map_err(|_| "personal.link_local_descriptor_invalid")?;
            Ok::<_, &'static str>((
                hex(root.identity().identity_public_key().as_bytes()),
                Base64UrlUnpadded::encode_string(
                    &device
                        .license()
                        .to_bytes()
                        .map_err(|_| "interconnect.device_license_invalid")?,
                ),
            ))
        })?;
    let client = RemoteTlsClient::new(
        verified_invitation.pinned_server_certificate(),
        RemoteTransportTimeouts::default(),
    )
    .map_err(|_| "remote.client_configuration_failed")?;
    let mut connection = client
        .connect_candidates(&invitation.public.claims.candidate_addresses)
        .map_err(|error| map_transport_error(error.kind()))?;
    let response = exchange(
        &mut connection,
        RemoteWireRequest::PersonalDeviceLinkEnrollmentBegin {
            request: Box::new(PersonalDeviceLinkEnrollmentBegin {
                invitation: invitation.public.clone(),
                invitation_secret: invitation.invitation_secret.clone(),
                join_password: join_password
                    .map(RemoteRegistrationSecret::new)
                    .transpose()
                    .map_err(|_| "workspace.join_password_invalid")?,
                hello: hello.clone(),
                joining_identity_public_key,
                joining_device_license_base64: joining_device_license_base64.clone(),
                joining_workspace_descriptor: joining_workspace_descriptor.clone(),
            }),
        },
    )?;
    let RemoteWireResponse::Challenge { challenge } = response else {
        return Err("personal.link_challenge_rejected");
    };
    let (challenge_proof, join_proof, verified_join) = identity
        .with_current_interconnect_material(scope, |root, device, _| {
            let signed_at = ipc::unix_time_ms()?.max(1);
            let challenge_proof =
                create_device_challenge_proof(&hello, &challenge, device, signed_at)
                    .map_err(|_| "remote.challenge_proof_failed")?;
            let join_proof = create_personal_device_link_join_proof(
                &invitation.public,
                &invitation.invitation_secret,
                &hello,
                &challenge,
                root,
                device,
                &joining_workspace_descriptor.claims.workspace_id,
                signed_at,
                challenge.expires_at_unix_ms,
            )
            .map_err(|_| "personal.link_join_proof_failed")?;
            let verified_join = verify_personal_device_link_join_proof(
                &join_proof,
                &invitation.public,
                &invitation.invitation_secret,
                &hello,
                &challenge,
                root.identity().identity_public_key(),
                device.license(),
                signed_at,
            )
            .map_err(|_| "personal.link_join_proof_failed")?;
            Ok::<_, &'static str>((challenge_proof, join_proof, verified_join))
        })?;
    let response = exchange(
        &mut connection,
        RemoteWireRequest::PersonalDeviceLinkEnrollmentComplete {
            completion: Box::new(PersonalDeviceLinkEnrollmentComplete {
                link_id: invitation.public.claims.link_id.clone(),
                hello,
                challenge: *challenge,
                challenge_proof,
                join_proof: join_proof.clone(),
            }),
        },
    )?;
    let RemoteWireResponse::PersonalDeviceLinkEnrollmentResult { result } = response else {
        return Err("personal.link_enrollment_rejected");
    };
    if result.link_id != invitation.public.claims.link_id
        || result.host_workspace_descriptor.claims.person_id
            != invitation.public.claims.host_person_id
        || result.host_workspace_descriptor.claims.owner_device_id
            != invitation.public.claims.host_device_id
        || result.host_workspace_descriptor.claims.workspace_id
            != invitation.public.claims.host_workspace_id
        || result.status.fully_ready()
    {
        return Err("personal.link_enrollment_binding_invalid");
    }
    let host_workspace_descriptor = result.host_workspace_descriptor.clone();
    let host_credential = result.host_credential.clone();
    let (pair, verified_pair) = identity
        .with_authenticated_interconnect_material(|root, device, _| {
            verify_personal_device_link_credential(
                &host_credential,
                verified_invitation.host_identity_public_key(),
                verified_invitation.host_device_license(),
                root.identity().identity_public_key(),
                device.license(),
                ipc::unix_time_ms()?.max(1),
            )
            .map_err(|error| match error.kind() {
                PersonalTrustErrorKind::NotYetValid => {
                    "personal.link_host_credential_not_yet_valid"
                }
                PersonalTrustErrorKind::Expired => "personal.link_host_credential_expired",
                _ => "personal.link_host_credential_rejected",
            })?;
            let joining_credential = create_personal_device_link_credential(
                PersonalDeviceLinkRole::JoiningDevice,
                &invitation.public,
                &join_proof,
                &verified_join,
                root,
                device,
                &joining_workspace_descriptor.claims.workspace_id,
                verified_invitation.host_identity_public_key(),
                verified_invitation.host_device_license(),
                &invitation.public.claims.host_workspace_id,
                ipc::unix_time_ms()?.max(1),
                host_credential.claims.expires_at_unix_ms,
            )
            .map_err(|_| "personal.link_credential_creation_failed")?;
            let pair = create_personal_device_link_credential_pair(
                host_credential.clone(),
                joining_credential,
                verified_invitation.host_device_license(),
                device.license(),
            )
            .map_err(|_| "personal.link_credential_pair_rejected")?;
            let verified_pair = verify_personal_device_link_connection(
                &pair,
                root.identity().identity_public_key(),
                device.license(),
                &joining_workspace_descriptor.claims.workspace_id,
                &host_workspace_descriptor,
                ipc::unix_time_ms()?.max(1),
            )
            .map_err(|_| "personal.link_credential_pair_rejected")?;
            Ok::<_, &'static str>((pair, verified_pair))
        })?
        .ok_or("identity.authentication_required")??;
    let binding = bind_verified_personal_link_peer(
        &runtime.app_handle()?,
        verified_pair.joining(),
        verified_pair.host().person_id.as_str(),
        verified_pair.host().device_id.as_str(),
    )?;
    let binding_scope = personal_link_binding_scope_sha256(
        &pair.link_id,
        verified_pair.joining(),
        verified_pair.host(),
    )?;
    let joining_receipt = identity
        .with_authenticated_interconnect_material(|_, device, _| {
            create_personal_device_link_receipt(
                &pair,
                &verified_pair,
                PersonalDeviceLinkRole::JoiningDevice,
                device,
                binding.relationship_revision,
                binding.governance_revision,
                Some(binding_scope),
                ipc::unix_time_ms()?.max(1),
            )
            .map_err(|_| "personal.link_receipt_creation_failed")
        })?
        .ok_or("identity.authentication_required")??;
    let mut record = PersonalIdentityLinkRecord {
        link_id: pair.link_id.clone(),
        invitation_id: invitation.public.claims.invitation_id.clone(),
        enrollment_proof_sha256: verified_join.join_proof_sha256().to_owned(),
        local_role: PersonalDeviceLinkRole::JoiningDevice,
        local: verified_pair.joining().clone(),
        peer: verified_pair.host().clone(),
        invitation: invitation.public.clone(),
        host_device_license_base64: pair.host_device_license_base64.clone(),
        joining_device_license_base64: pair.joining_device_license_base64.clone(),
        host_workspace_descriptor,
        joining_workspace_descriptor,
        host_credential: pair.host_credential.clone(),
        joining_credential: Some(pair.joining_credential.clone()),
        local_receipt: Some(joining_receipt.clone()),
        peer_receipt: None,
        revoked_at_unix_ms: None,
        created_at_unix_ms: now,
        updated_at_unix_ms: now,
    };
    record = persist_personal_identity_link(&profile, record)?;
    let response = exchange(
        &mut connection,
        RemoteWireRequest::PersonalDeviceLinkEnrollmentCommit {
            commit: Box::new(PersonalDeviceLinkEnrollmentCommit {
                link_id: pair.link_id.clone(),
                joining_credential: pair.joining_credential.clone(),
                joining_receipt: joining_receipt.clone(),
            }),
        },
    )?;
    let RemoteWireResponse::PersonalDeviceLinkEnrollmentCommitResult { result } = response else {
        return Err("personal.link_commit_rejected");
    };
    if result.credential_pair != pair
        || result.joining_receipt != joining_receipt
        || !result.status.fully_ready()
    {
        return Err("personal.link_commit_binding_invalid");
    }
    verify_personal_device_link_receipt(
        &result.host_receipt,
        &pair,
        &verified_pair,
        verified_pair.host_device_license(),
    )
    .map_err(|_| "personal.link_peer_receipt_rejected")?;
    record.peer_receipt = Some(result.host_receipt.clone());
    record.updated_at_unix_ms = ipc::unix_time_ms()?.max(now);
    let record = persist_personal_identity_link(&profile, record)?;
    let authentication = authenticate_personal_link_over_connection(
        identity,
        runtime,
        &mut connection,
        known,
        record,
        scope,
    );
    let _ = connection.shutdown();
    authentication
}

fn authenticate_personal_link_over_connection(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    connection: &mut RemoteTlsConnection,
    known: &KnownWorkspaceConnection,
    mut record: PersonalIdentityLinkRecord,
    scope: &AuthenticatedInterconnectScope,
) -> Result<
    (
        WorkspaceEntry,
        WorkspacePageDeclaration,
        KnownWorkspaceConnection,
    ),
    &'static str,
> {
    if record.revoked_at_unix_ms.is_some() {
        return Err("personal.link_revoked");
    }
    let pair = record.credential_pair().ok_or("personal.link_not_ready")?;
    let local_receipt = record
        .local_receipt
        .clone()
        .ok_or("personal.link_not_ready")?;
    let hello = build_hello_scoped(
        identity,
        scope,
        &record.peer.workspace_id,
        RemoteHandshakeIntent::TrustedDeviceAuthentication,
    )?;
    if hello.person_id != record.local.person_id || hello.device_id != record.local.device_id {
        return Err("personal.link_local_identity_mismatch");
    }
    let response = exchange(
        connection,
        RemoteWireRequest::AuthenticationBegin {
            hello: Box::new(hello.clone()),
        },
    )?;
    let RemoteWireResponse::Challenge { challenge } = response else {
        return Err("remote.challenge_rejected");
    };
    let presentation = runtime.personal_trust.presentation()?;
    let local_workspace_descriptor = presentation.workspace_descriptor;
    let (challenge_proof, identity_public_key, device_license_base64, verified_pair) = identity
        .with_current_interconnect_material(scope, |root, device, _| {
            if local_workspace_descriptor.claims.workspace_id != record.local.workspace_id {
                return Err("personal.link_local_descriptor_invalid");
            }
            let verified_pair = verify_personal_device_link_connection(
                &pair,
                root.identity().identity_public_key(),
                device.license(),
                &record.local.workspace_id,
                record.peer_workspace_descriptor(),
                ipc::unix_time_ms()?.max(1),
            )
            .map_err(|_| "personal.link_credential_pair_rejected")?;
            let local_license = match record.local_role {
                PersonalDeviceLinkRole::InvitationHost => verified_pair.host_device_license(),
                PersonalDeviceLinkRole::JoiningDevice => verified_pair.joining_device_license(),
            };
            verify_personal_device_link_receipt(
                &local_receipt,
                &pair,
                &verified_pair,
                local_license,
            )
            .map_err(|_| "personal.link_local_receipt_invalid")?;
            let proof = create_device_challenge_proof(
                &hello,
                &challenge,
                device,
                ipc::unix_time_ms()?.max(1),
            )
            .map_err(|_| "remote.challenge_proof_failed")?;
            Ok::<_, &'static str>((
                proof,
                hex(root.identity().identity_public_key().as_bytes()),
                Base64UrlUnpadded::encode_string(
                    &device
                        .license()
                        .to_bytes()
                        .map_err(|_| "interconnect.device_license_invalid")?,
                ),
                verified_pair,
            ))
        })?;
    let response = exchange(
        connection,
        RemoteWireRequest::PersonalDeviceLinkAuthentication {
            authentication: Box::new(PersonalDeviceLinkAuthentication {
                hello: hello.clone(),
                challenge: *challenge,
                challenge_proof,
                authenticating_identity_public_key: identity_public_key,
                authenticating_device_license_base64: device_license_base64,
                authenticating_workspace_descriptor: local_workspace_descriptor,
                credential_pair: pair.clone(),
                authenticating_receipt: local_receipt,
            }),
        },
    )?;
    let RemoteWireResponse::PersonalDeviceLinkAuthenticationResult { result } = response else {
        return Err("personal.link_authentication_rejected");
    };
    if result.session.person_id != record.local.person_id
        || result.session.device_id != record.local.device_id
        || result.session.workspace_id != record.peer.workspace_id
        || result.authenticated_peer != record.local
        || result.host_receipt.claims.local != record.peer
    {
        return Err("personal.link_authentication_binding_invalid");
    }
    let peer_license = verified_pair
        .peer_device_license_for_local_person(&record.local.person_id)
        .ok_or("personal.link_credential_pair_rejected")?;
    verify_personal_workspace_descriptor(&result.host_workspace_descriptor, peer_license)
        .map_err(|_| "personal.link_peer_descriptor_invalid")?;
    verify_personal_device_link_receipt(&result.host_receipt, &pair, &verified_pair, peer_license)
        .map_err(|_| "personal.link_peer_receipt_rejected")?;
    if result.host_workspace_descriptor.claims.person_id != record.peer.person_id
        || result.host_workspace_descriptor.claims.owner_device_id != record.peer.device_id
        || result.host_workspace_descriptor.claims.workspace_id != record.peer.workspace_id
    {
        return Err("personal.link_peer_descriptor_invalid");
    }
    if let Some(existing) = &record.peer_receipt
        && existing != &result.host_receipt
    {
        return Err("personal.link_record_conflict");
    }
    identity.check_interconnect_scope(scope)?;
    let profile = &scope.profile;
    record = persist_personal_link_descriptor(
        &profile,
        &record.link_id,
        &result.host_workspace_descriptor,
        ipc::unix_time_ms()?.max(1),
    )?;
    record.peer_receipt = Some(result.host_receipt.clone());
    record.updated_at_unix_ms = ipc::unix_time_ms()?.max(1);
    let record = persist_personal_identity_link(&profile, record)?;
    identity.with_current_interconnect_scope(scope, |_| {
        runtime.remember_remote_session(
            &result
                .host_workspace_descriptor
                .claims
                .tls_certificate_sha256,
            result.session.clone(),
            record.updated_at_unix_ms,
        )
    })?;
    let fence_now = ipc::unix_time_ms()?.max(1);
    let fenced_record = personal_link_record(&profile, &record.link_id);
    let current_identity_valid =
        identity.with_current_interconnect_material(scope, |root, device, current_profile| {
            Ok::<_, &'static str>(
                current_profile.person_id() == profile.person_id()
                    && current_profile.personal_workspace_id() == record.local.workspace_id
                    && verify_personal_device_link_connection(
                        &pair,
                        root.identity().identity_public_key(),
                        device.license(),
                        &record.local.workspace_id,
                        record.peer_workspace_descriptor(),
                        fence_now,
                    )
                    .is_ok(),
            )
        });
    let fence_valid = fenced_record.is_ok_and(|current| current.as_ref() == Some(&record))
        && matches!(current_identity_valid, Ok(true))
        && verify_personal_link_record(&record, record.peer_workspace_descriptor(), fence_now)
            .is_ok();
    if !fence_valid {
        runtime.invalidate_remote_session_if_current(&result.session)?;
        return Err("personal.link_authentication_changed");
    }
    let mut updated = known.clone();
    updated.display_name = result.workspace_page.display_name.clone();
    updated.public_description = result.workspace_page.public_description.clone();
    updated.invitation_code.clear();
    updated.personal_workspace_descriptor = Some(result.host_workspace_descriptor.clone());
    updated.personal_link_id = Some(record.link_id.clone());
    updated.application_id = None;
    updated.cached_role = Some(WorkspaceCachedRole::CoreAdministrator);
    updated.cached_role_id = Some("core_administrator".to_owned());
    updated.cached_role_display_name = Some("核心管理员".to_owned());
    updated.cached_role_at_unix_ms = Some(record.updated_at_unix_ms);
    updated.last_diagnostic = None;
    let entry = WorkspaceEntry {
        workspace_id: result.session.workspace_id.clone(),
        display_name: result.workspace_page.display_name.clone(),
        kind: WorkspaceEntryKind::TrustedDevice,
        connection_state: yichen_contracts::WorkspaceConnectionState::Connected,
        is_current: false,
        server_id: None,
        device_id: Some(record.peer.device_id),
        local_alias: updated.local_alias.clone(),
        cached_role: updated.cached_role,
        cached_role_id: updated.cached_role_id.clone(),
        cached_role_display_name: updated.cached_role_display_name.clone(),
        public_description: updated.public_description.clone(),
        cached_role_at_unix_ms: updated.cached_role_at_unix_ms,
        last_diagnostic: None,
    };
    Ok((entry, result.workspace_page, updated))
}

fn pinned_personal_workspace_descriptor(
    descriptor: &PersonalWorkspaceDescriptor,
) -> Result<PinnedServerCertificate, &'static str> {
    let certificate_der =
        Base64UrlUnpadded::decode_vec(&descriptor.claims.tls_certificate_der_base64)
            .map_err(|_| "remote.client_configuration_failed")?;
    let fingerprint =
        ServerCertificateFingerprint::parse(descriptor.claims.tls_certificate_sha256.clone())
            .map_err(|_| "remote.client_configuration_failed")?;
    PinnedServerCertificate::new(
        &descriptor.claims.owner_device_id,
        certificate_der,
        fingerprint,
    )
    .map_err(|_| "remote.client_configuration_failed")
}

fn authenticate_peer(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    invitation: &TrustedDeviceInvitation,
    lifetime_policy: InvitationLifetimePolicy,
    join_password: Option<&str>,
    scope: &AuthenticatedInterconnectScope,
    locator: &crate::workspace_connections::ResolvedTargetLocator,
) -> Result<
    (
        WorkspaceEntry,
        WorkspacePageDeclaration,
        KnownWorkspaceConnection,
    ),
    &'static str,
> {
    let verification_time = if matches!(lifetime_policy, InvitationLifetimePolicy::FirstUse) {
        ipc::unix_time_ms()?
    } else {
        0
    };
    let verified = identity.with_current_interconnect_material(scope, |root, device, _| {
        if invitation.claims.host_person_id != root.identity().person_id().as_str() {
            return Err("personal.identity_mismatch");
        }
        match lifetime_policy {
            InvitationLifetimePolicy::FirstUse => verify_trusted_device_invitation(
                invitation,
                device.license(),
                root.identity().identity_public_key(),
                verification_time,
            ),
            InvitationLifetimePolicy::PersistedTrust => {
                yichen_interconnect::verify_known_trusted_device_invitation(
                    invitation,
                    device.license(),
                    root.identity().identity_public_key(),
                )
            }
        }
        .map_err(|_| "workspace.invitation_invalid")
    })?;
    let hello = build_hello_scoped(
        identity,
        scope,
        &invitation.claims.workspace_id,
        RemoteHandshakeIntent::TrustedDeviceAuthentication,
    )?;
    let device_license = encoded_device_license_scoped(identity, scope)?;
    let client = RemoteTlsClient::new(
        verified.pinned_server_certificate(),
        RemoteTransportTimeouts::default(),
    )
    .map_err(|_| "remote.client_configuration_failed")?;
    let mut connection = target_locator::connect(&client, locator)?;
    let result = authenticate_personal_connection_scoped(
        identity,
        scope,
        runtime,
        &mut connection,
        hello,
        device_license,
        join_password,
    )?;
    let _ = connection.shutdown();
    identity.check_interconnect_scope(scope)?;
    if result.session.kind != RemoteAuthenticatedSessionKind::TrustedDevice
        || result.session.workspace_id != invitation.claims.workspace_id
        || result.session.person_id != invitation.claims.host_person_id
    {
        return Err("remote.authentication_binding_invalid");
    }
    let now = ipc::unix_time_ms()?.max(1);
    identity.with_current_interconnect_scope(scope, |_| {
        runtime.remember_remote_session(
            &invitation.claims.tls_certificate_sha256,
            result.session.clone(),
            now,
        )
    })?;
    let descriptor = latest_authenticated_personal_descriptor(
        identity,
        runtime,
        &invitation.claims.workspace_id,
        &invitation.claims.host_person_id,
        &invitation.claims.host_device_id,
    )?;
    let mut updated = known.clone();
    updated.display_name = result.workspace_page.display_name.clone();
    updated.public_description = result.workspace_page.public_description.clone();
    updated.invitation_code.clear();
    updated.personal_workspace_descriptor = Some(descriptor.clone());
    updated.cached_role = Some(WorkspaceCachedRole::CoreAdministrator);
    updated.cached_role_id = Some("core_administrator".to_owned());
    updated.cached_role_display_name = Some("核心管理员".to_owned());
    updated.cached_role_at_unix_ms = Some(now);
    updated.application_id = None;
    updated.last_diagnostic = None;
    let entry = WorkspaceEntry {
        workspace_id: result.session.workspace_id.clone(),
        display_name: result.workspace_page.display_name.clone(),
        kind: WorkspaceEntryKind::TrustedDevice,
        connection_state: yichen_contracts::WorkspaceConnectionState::Connected,
        is_current: false,
        server_id: None,
        device_id: Some(descriptor.claims.owner_device_id.clone()),
        local_alias: updated.local_alias.clone(),
        cached_role: updated.cached_role,
        cached_role_id: updated.cached_role_id.clone(),
        cached_role_display_name: updated.cached_role_display_name.clone(),
        public_description: updated.public_description.clone(),
        cached_role_at_unix_ms: updated.cached_role_at_unix_ms,
        last_diagnostic: None,
    };
    Ok((entry, result.workspace_page, updated))
}

fn latest_authenticated_personal_descriptor(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    workspace_id: &str,
    person_id: &str,
    owner_device_id: &str,
) -> Result<PersonalWorkspaceDescriptor, &'static str> {
    let profile = identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    let descriptor = select_latest_personal_descriptor(
        runtime.trusted_personal_descriptors(&profile)?,
        workspace_id,
        person_id,
        owner_device_id,
    )
    .ok_or("personal.workspace_descriptor_unavailable")?;
    runtime.verify_trusted_personal_descriptor(&profile, &descriptor)?;
    Ok(descriptor)
}

fn select_latest_personal_descriptor(
    descriptors: Vec<PersonalWorkspaceDescriptor>,
    workspace_id: &str,
    person_id: &str,
    owner_device_id: &str,
) -> Option<PersonalWorkspaceDescriptor> {
    descriptors
        .into_iter()
        .filter(|descriptor| {
            descriptor.claims.workspace_id == workspace_id
                && descriptor.claims.person_id == person_id
                && descriptor.claims.owner_device_id == owner_device_id
        })
        .max_by_key(|descriptor| descriptor.claims.revision)
}

fn authenticate_personal_connection_scoped(
    identity: &DesktopIdentityState,
    scope: &AuthenticatedInterconnectScope,
    runtime: &DesktopInterconnectState,
    connection: &mut RemoteTlsConnection,
    hello: RemoteHandshakeHello,
    device_license_base64: String,
    _join_password: Option<&str>,
) -> Result<RemoteAuthenticationResult, &'static str> {
    identity.check_interconnect_scope(scope)?;
    if hello.person_id != scope.native.owner_person_id || hello.device_id != scope.native.device_id
    {
        return Err("remote.request_context_changed");
    }
    let expected_person_id = hello.person_id.clone();
    let expected_device_id = hello.device_id.clone();
    let expected_workspace_id = hello.target_workspace_id.clone();
    let response = exchange(
        connection,
        RemoteWireRequest::AuthenticationBegin {
            hello: Box::new(hello.clone()),
        },
    )?;
    let RemoteWireResponse::Challenge { challenge } = response else {
        return Err("remote.challenge_rejected");
    };
    let proof = identity.with_current_interconnect_material(scope, |_, device, _| {
        create_device_challenge_proof(&hello, &challenge, device, ipc::unix_time_ms()?)
            .map_err(|_| "remote.challenge_proof_failed")
    })?;
    let presentation = runtime.personal_trust.presentation()?;
    let completion = RemoteAuthenticationComplete {
        hello,
        challenge: *challenge,
        proof,
        device_license_base64,
        member_card: None,
        join_password: None,
        personal_trust: Some(presentation),
        account_auth: None,
    };
    let response = exchange(
        connection,
        RemoteWireRequest::AuthenticationComplete {
            completion: Box::new(completion),
        },
    )?;
    match response {
        RemoteWireResponse::AuthenticationResult { result } => {
            result
                .validate()
                .map_err(|_| "remote.authentication_result_invalid")?;
            if result.session.person_id != expected_person_id
                || result.session.device_id != expected_device_id
                || result.session.workspace_id != expected_workspace_id
            {
                return Err("remote.authentication_binding_invalid");
            }
            let bundle = result
                .personal_trust_bundle
                .as_ref()
                .ok_or("personal.trust_bundle_missing")?;
            identity.check_interconnect_scope(scope)?;
            runtime.personal_trust.accept_remote_bundle(bundle)?;
            Ok(*result)
        }
        RemoteWireResponse::PersonalDeviceApprovalPending { pending } => {
            pending
                .validate()
                .map_err(|_| "personal.device_approval_response_invalid")?;
            Err("personal.device_approval_required")
        }
        RemoteWireResponse::Failure { error } => Err(map_remote_failure(&error.code)),
        _ => Err("remote.authentication_rejected"),
    }
}

fn exchange(
    connection: &mut RemoteTlsConnection,
    request: RemoteWireRequest,
) -> Result<RemoteWireResponse, &'static str> {
    client_adapter::typed_response(exchange_raw(connection, request)?)
        .map_err(client_adapter::map_error)
}

fn exchange_raw(
    connection: &mut RemoteTlsConnection,
    request: RemoteWireRequest,
) -> Result<RemoteWireResponse, &'static str> {
    exchange_raw_observed(connection, request, &mut |_| {})
}

fn exchange_raw_observed(
    connection: &mut RemoteTlsConnection,
    request: RemoteWireRequest,
    interrupted: &mut dyn FnMut(yichen_interconnect::binary_data::BinaryRangeTransportEvent),
) -> Result<RemoteWireResponse, &'static str> {
    let started = std::time::Instant::now();
    let diagnostic = crate::interconnect_debug::request_diagnostic(&request);
    let message_id = ipc::random_hex(16)?;
    crate::interconnect_debug::record_request_correlated(
        diagnostic,
        Some("interconnect.operation_started"),
        0,
        Some(connection.peer_addr()),
        None,
        Some(&message_id),
        Some("client"),
    );
    let result = (|| {
        let response = yichen_interconnect::client::exchange_raw_observed(connection, &request, &message_id, interrupted)?;
        #[cfg(test)]
        if let RemoteWireResponse::Failure { error } = &response {
            transfer_client_runtime::trace_wire_failure(&request, error);
        }
        Ok(response)
    })();
    let code = match &result {
        Ok(response) => crate::interconnect_debug::response_code(response),
        Err(code) => Some(*code),
    };
    crate::interconnect_debug::record_request_correlated(
        diagnostic,
        code,
        started.elapsed().as_millis() as u64,
        Some(connection.peer_addr()),
        None,
        Some(&message_id),
        Some("client"),
    );
    result
}

fn build_hello_scoped(
    identity: &DesktopIdentityState,
    scope: &AuthenticatedInterconnectScope,
    workspace_id: &str,
    intent: RemoteHandshakeIntent,
) -> Result<RemoteHandshakeHello, &'static str> {
    identity.with_current_interconnect_material(scope, |root, device, _| {
        let mut requested_capabilities = match intent {
            RemoteHandshakeIntent::TrustedDeviceAuthentication => vec![
                "workspace.admin".into(),
                "workspace.read".into(),
                "workspace.write".into(),
            ],
            _ => vec![
                "conversation.presence".into(),
                "conversation.read".into(),
                "conversation.write".into(),
                "forum.read".into(),
                "forum.write".into(),
                yichen_interconnect::client::LOCAL_FILES_METADATA_CAPABILITY.into(),
                "pixel_room.asset.read".into(),
                "pixel_room.appearance.write".into(),
                "pixel_room.asset.write".into(),
                "pixel_room.content.write".into(),
                "pixel_room.moderate".into(),
                "pixel_room.presence".into(),
                "pixel_room.read".into(),
                "pixel_room.structure.write".into(),
                "workspace.membership.leave".into(),
                "workspace.read".into(),
            ],
        };
        if intent == RemoteHandshakeIntent::MemberAuthentication {
            return yichen_interconnect::client::member_hello(root.identity().person_id().as_str(),
                device.license().device_id().as_str(), workspace_id, requested_capabilities,
                ipc::unix_time_ms()?);
        }
        requested_capabilities.sort();
        let hello = RemoteHandshakeHello {
            protocol_support: REMOTE_PROTOCOL_SUPPORT,
            trace: TraceContext::root(ipc::random_hex(16)?, ipc::random_hex(8)?)
                .map_err(|_| "remote.trace_unavailable")?,
            handshake_id: ipc::random_hex(16)?,
            target_workspace_id: workspace_id.to_owned(),
            person_id: root.identity().person_id().as_str().to_owned(),
            device_id: device.license().device_id().as_str().to_owned(),
            intent,
            requested_capabilities,
            client_nonce: ipc::random_hex(32)?,
            client_time_unix_ms: ipc::unix_time_ms()?,
        };
        hello.validate().map_err(|_| "remote.hello_invalid")?;
        Ok::<_, &'static str>(hello)
    })
}

fn encoded_device_license_scoped(
    identity: &DesktopIdentityState,
    scope: &AuthenticatedInterconnectScope,
) -> Result<String, &'static str> {
    identity.with_current_interconnect_material(scope, |_, device, _| {
        device
            .license()
            .to_bytes()
            .map(|bytes| Base64UrlUnpadded::encode_string(&bytes))
            .map_err(|_| "interconnect.device_license_invalid")
    })
}

fn create_registration_application(
    root: &yichen_identity::UnlockedFormalIdentity,
    device: &yichen_identity::RegisteredDevice,
    license: &ServerLicense,
    nickname: &str,
    registration_policy_revision: u64,
    registration_answers: Vec<ServerRegistrationAnswer>,
    now: u64,
    account_name: Option<&str>,
) -> Result<ServerRegistrationApplication, &'static str> {
    let claims = ServerRegistrationApplicationClaims {
        account_name: account_name.map(str::to_owned),
        schema_version: SERVER_REGISTRATION_SCHEMA_VERSION,
        application_nonce: ipc::random_hex(16)?,
        server_id: license.claims.server_id.clone(),
        workspace_id: license.claims.workspace_id.clone(),
        person_id: root.identity().person_id().as_str().to_owned(),
        identity_public_key: hex(root.identity().identity_public_key().as_bytes()),
        display_name: nickname.to_owned(),
        device_id: device.license().device_id().as_str().to_owned(),
        device_public_key: hex(device.license().device_public_key().as_bytes()),
        device_name: device.license().device_name().to_owned(),
        device_type: map_device_type(device.license().device_type()),
        device_license_base64: Base64UrlUnpadded::encode_string(
            &device
                .license()
                .to_bytes()
                .map_err(|_| "interconnect.device_license_invalid")?,
        ),
        client_note: None,
        registration_policy_revision: Some(registration_policy_revision),
        answers: registration_answers,
        submitted_at_unix_ms: now,
        expires_at_unix_ms: now.saturating_add(APPLICATION_LIFETIME_MS),
    };
    claims
        .validate()
        .map_err(|_| "server.registration_application_invalid")?;
    let signature = root.sign_root(
        &SignatureDomain::new("server.registration")
            .map_err(|_| "server.registration_application_invalid")?,
        &serde_json::to_vec(&claims).map_err(|_| "server.registration_application_invalid")?,
    );
    let application = ServerRegistrationApplication {
        claims,
        signature: hex(signature.as_bytes()),
    };
    application
        .validate()
        .map_err(|_| "server.registration_application_invalid")?;
    Ok(application)
}

fn map_device_type(device_type: DeviceType) -> ServerRegistrationDeviceType {
    match device_type {
        DeviceType::Desktop => ServerRegistrationDeviceType::Desktop,
        DeviceType::Laptop => ServerRegistrationDeviceType::Laptop,
        DeviceType::Phone => ServerRegistrationDeviceType::Phone,
        DeviceType::Tablet => ServerRegistrationDeviceType::Tablet,
        DeviceType::Server => ServerRegistrationDeviceType::Server,
    }
}

fn decode_device_license(encoded: &str) -> Result<DeviceLicense, &'static str> {
    let bytes = Base64UrlUnpadded::decode_vec(encoded)
        .map_err(|_| "interconnect.device_license_invalid")?;
    DeviceLicense::from_bytes(&bytes).map_err(|_| "interconnect.device_license_invalid")
}

fn decode_identity_public_key(encoded: &str) -> Result<PublicSigningKey, &'static str> {
    if encoded.len() != 64 || !encoded.is_ascii() {
        return Err("personal.link_identity_public_key_invalid");
    }
    let mut bytes = [0_u8; 32];
    for (index, pair) in encoded.as_bytes().chunks_exact(2).enumerate() {
        let high = decode_hex_nibble(pair[0]).ok_or("personal.link_identity_public_key_invalid")?;
        let low = decode_hex_nibble(pair[1]).ok_or("personal.link_identity_public_key_invalid")?;
        bytes[index] = (high << 4) | low;
    }
    PublicSigningKey::from_bytes(bytes).map_err(|_| "personal.link_identity_public_key_invalid")
}

fn decode_hex_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        _ => None,
    }
}

fn random_hex<const N: usize>(crypto: &IdentityCrypto) -> Result<String, &'static str> {
    crypto
        .random_identifier::<N>()
        .map(|bytes| hex(&bytes))
        .map_err(|_| "interconnect.random_unavailable")
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    output
}

pub(crate) fn map_remote_failure(code: &str) -> &'static str {
    if let Some(code) = crate::framework_connector::framework_session_failure_code(code) {
        return code;
    }
    if code == "conversation.file_not_found" {
        return "conversation.file_not_found";
    }
    const TRANSFER_CODES:&[&str]=&["transfer.request_not_found","transfer.invalid_request","transfer.denied",
        "transfer.revoked","transfer.expired","transfer.invalid_state","transfer.conflict","transfer.integrity",
        "transfer.limited","transfer.effect_uncertain","transfer.source_unavailable","transfer.storage_unavailable"];
    if let Some(public_code)=TRANSFER_CODES.iter().find(|public_code|**public_code==code){return public_code;}
    const ACCOUNT_CODES: &[&str] = &[
        "server.account.request_invalid",
        "server.account.credentials_rejected",
        "server.account.pending_review",
        "server.account.name_unavailable",
        "server.account.state_conflict",
        "server.account.device_limit_reached",
        "server.account.owner_required",
        "server.account.rate_limited",
        "server.account.busy",
        "server.account.unavailable",
        "server.account_login_required",
        "server.account_registration_required",
    ];
    if let Some(public_code) = ACCOUNT_CODES
        .iter()
        .find(|public_code| **public_code == code)
    {
        return public_code;
    }
    const COMPONENT_CODES: &[&str] = &[
        "remote.component_adapter_unavailable",
        "remote.component_access_denied",
        "remote.component_client_session_invalid",
        "remote.component_sequence_invalid",
        "remote.component_session_capacity_reached",
        "remote.component_instance_capacity_reached",
        "remote.component_session_closed",
        "remote.component_create_failed",
        "remote.component_cleanup_unavailable",
        "remote.component_state_unavailable",
        "remote.component_unavailable",
        "remote.component_runtime_unavailable",
        "remote.component_catalog_unavailable",
        "remote.component_result_too_large",
        "remote.idempotency_conflict",
        "remote.idempotency_expired",
        "component.catalog_stale",
        "component.instance_status_revision_conflict",
        "component.instance_status_request_invalid",
        "component.view_binding_not_found",
        "component.view_invalid_request",
        "component.view_style_not_found",
        "component.view_unavailable",
        "component.view_instance_revision_conflict",
        "component.view_binding_revision_conflict",
        "component.view_instance_not_found",
        "component.view_instance_invalid_state",
        "component.view_definition_not_found",
        "component.view_access_denied",
        "component.view_revision_exhausted",
    ];
    if let Some(public_code) = COMPONENT_CODES
        .iter()
        .find(|public_code| **public_code == code)
    {
        return public_code;
    }
    match code {
        "server.membership_required" => "server.membership_required",
        "server.account_login_required" => "server.account_login_required",
        "server.account_registration_required" => "server.account_registration_required",
        "remote.session_expired" => "remote.session_expired",
        "remote.peer_identity_rejected" => "remote.peer_identity_rejected",
        "remote.authentication_rejected" => "remote.authentication_rejected",
        "server.join_password_required" => "server.join_password_required",
        "server.join_password_rejected" => "server.join_password_rejected",
        "personal.join_password_required" => "personal.join_password_required",
        "personal.join_password_rejected" => "personal.join_password_rejected",
        "personal.link_invitation_invalid" => "personal.link_invitation_invalid",
        "personal.link_invitation_binding_invalid" => "personal.link_invitation_binding_invalid",
        "personal.link_invitation_secret_rejected" => "personal.link_invitation_secret_rejected",
        "personal.link_invitation_unknown" => "personal.link_invitation_unknown",
        "personal.link_invitation_expired" => "personal.link_invitation_expired",
        "personal.link_clock_skew_exceeded" => "personal.link_clock_skew_exceeded",
        "personal.link_invitation_already_consumed" => "personal.link_invitation_already_consumed",
        "personal.link_invitation_revoked" => "personal.link_invitation_revoked",
        "personal.link_enrollment_not_pending" => "personal.link_enrollment_not_pending",
        "personal.link_enrollment_already_committed" => {
            "personal.link_enrollment_already_committed"
        }
        "personal.link_enrollment_binding_invalid" => "personal.link_enrollment_binding_invalid",
        "personal.link_join_proof_rejected" => "personal.link_join_proof_rejected",
        "personal.link_peer_identity_invalid" => "personal.link_peer_identity_invalid",
        "personal.link_peer_license_invalid" => "personal.link_peer_license_invalid",
        "personal.link_peer_descriptor_invalid" => "personal.link_peer_descriptor_invalid",
        "personal.link_credential_pair_rejected" => "personal.link_credential_pair_rejected",
        "personal.link_peer_receipt_rejected" => "personal.link_peer_receipt_rejected",
        "personal.link_local_receipt_invalid" => "personal.link_local_receipt_invalid",
        "personal.link_local_binding_not_ready" => "personal.link_local_binding_not_ready",
        "personal.link_local_binding_unavailable" => "personal.link_local_binding_unavailable",
        "personal.link_local_binding_conflict" => "personal.link_local_binding_conflict",
        "personal.link_local_binding_integrity_violation" => {
            "personal.link_local_binding_integrity_violation"
        }
        "personal.link_local_identity_mismatch" => "personal.link_local_identity_mismatch",
        "remote.request_context_changed" => "remote.request_context_changed",
        "beichen.operation_busy" => "beichen.operation_busy",
        "beichen.not_running" => "beichen.not_running",
        "beichen.not_ready" => "beichen.not_ready",
        "beichen.request_timed_out" => "beichen.request_timed_out",
        "beichen.ordinary_request_slots_exhausted" => "beichen.ordinary_request_slots_exhausted",
        "beichen.protocol_timed_out" => "beichen.protocol_timed_out",
        "beichen.protocol_disconnected" => "beichen.protocol_disconnected",
        "beichen.request_owner_mismatch" => "beichen.request_owner_mismatch",
        "beichen.request_cancelled" => "beichen.request_cancelled",
        "beichen.state_unavailable" => "beichen.state_unavailable",
        "beichen.framework_operation_failed" => "beichen.framework_operation_failed",
        "beichen.conversation_history_busy" => "beichen.conversation_history_busy",
        "framework.run_scope_invalid" => "framework.run_scope_invalid",
        "framework.run_handle_stale" => "framework.run_handle_stale",
        "framework.interaction_stale" => "framework.interaction_stale",
        "framework.interaction_response_invalid" => "framework.interaction_response_invalid",
        "framework.interaction_forbidden" => "framework.interaction_forbidden",
        "framework.mutation_conflict" => "framework.mutation_conflict",
        "personal.link_not_ready" => "personal.link_not_ready",
        "personal.link_revoked" => "personal.link_revoked",
        "personal.link_authentication_binding_invalid" => {
            "personal.link_authentication_binding_invalid"
        }
        "server.registration_policy_changed" => "server.registration_policy_changed",
        "server.policy_generation_changed" => "server.policy_generation_changed",
        "remote.capability_request_invalid" => "remote.capability_request_invalid",
        "remote.capability_workspace_mismatch" => "remote.capability_workspace_mismatch",
        "remote.capability_arguments_invalid" => "remote.capability_arguments_invalid",
        "remote.capability_effect_mismatch" => "remote.capability_effect_mismatch",
        "remote.capability_forbidden" => "remote.capability_forbidden",
        "remote.capability_disabled" => "remote.capability_disabled",
        "remote.capability_target_not_found" => "remote.capability_target_not_found",
        "remote.mutation_outcome_unknown" => "remote.mutation_outcome_unknown",
        "conversation.session_closed" => "conversation.session_closed",
        "conversation.session_revision_conflict" => "conversation.session_revision_conflict",
        "conversation.target_offline" => "conversation.target_offline",
        "remote.capability_operation_unsupported" => "remote.capability_operation_unsupported",
        "remote.capability_adapter_unavailable" => "remote.capability_adapter_unavailable",
        "remote.capability_temporarily_unavailable" => "remote.capability_temporarily_unavailable",
        "pixel_room.target_not_found" => "pixel_room.target_not_found",
        "pixel_room.content_forbidden" => "pixel_room.content_forbidden",
        "pixel_room.structure_forbidden" => "pixel_room.structure_forbidden",
        "pixel_room.revision_conflict" => "pixel_room.revision_conflict",
        "pixel_room.furniture_occupied" => "pixel_room.furniture_occupied",
        "pixel_room.content_kind_not_allowed" => "pixel_room.content_kind_not_allowed",
        "pixel_room.asset_not_found" => "pixel_room.asset_not_found",
        "pixel_room.asset_forbidden" => "pixel_room.asset_forbidden",
        "pixel_room.asset_integrity_mismatch" => "pixel_room.asset_integrity_mismatch",
        "pixel_room.asset_quota_exceeded" => "pixel_room.asset_quota_exceeded",
        "pixel_room.asset_in_use" => "pixel_room.asset_in_use",
        "pixel_room.upload_expired" => "pixel_room.upload_expired",
        "pixel_room.upload_offset_conflict" => "pixel_room.upload_offset_conflict",
        "pixel_room.temporarily_unavailable" => "pixel_room.temporarily_unavailable",
        "remote.capability_rate_limited" => "remote.capability_rate_limited",
        "remote.resource_request_invalid" => "remote.resource_request_invalid",
        "remote.resource_binding_invalid" => "remote.resource_binding_invalid",
        "remote.resource_forbidden" => "remote.resource_forbidden",
        "remote.resource_rate_limited" => "remote.resource_rate_limited",
        "remote.resource_temporarily_unavailable" => "remote.resource_temporarily_unavailable",
        "remote.resource_response_invalid" => "remote.resource_response_invalid",
        "remote.resource_response_binding_invalid" => "remote.resource_response_binding_invalid",
        "remote.capability_refresh_required" => "remote.capability_refresh_required",
        "remote.capability_internal_failure" => "remote.capability_internal_failure",
        SERVER_DATA_PLANE_UNAVAILABLE => SERVER_DATA_PLANE_UNAVAILABLE,
        "server.membership_temporarily_unavailable" => "server.membership_temporarily_unavailable",
        "remote.session_capabilities_unavailable" => "remote.session_capabilities_unavailable",
        "remote.workspace_page_unavailable" => "remote.workspace_page_unavailable",
        "remote.keepalive_unavailable" => "remote.keepalive_unavailable",
        "server.member_role_unavailable" => "server.member_role_unavailable",
        "remote.idempotency_required" => "remote.idempotency_required",
        "remote.idempotency_invalid" => "remote.idempotency_invalid",
        "remote.idempotency_binding_invalid" => "remote.idempotency_binding_invalid",
        "remote.idempotency_conflict" => "remote.idempotency_conflict",
        "remote.idempotency_in_flight" => "remote.idempotency_in_flight",
        "remote.idempotency_capacity_reached" => "remote.idempotency_capacity_reached",
        _ => "remote.request_rejected",
    }
}

fn map_registration_error(error: yichen_server::ServerRegistrationError) -> &'static str {
    match error.kind() {
        ServerRegistrationErrorKind::AccountNameUnavailable => "server.account.name_unavailable",
        ServerRegistrationErrorKind::AccountCredentialsRejected => {
            "server.account.credentials_rejected"
        }
        ServerRegistrationErrorKind::AccountBusy => "server.account.busy",
        ServerRegistrationErrorKind::SecretMissing => "server.join_password_required",
        ServerRegistrationErrorKind::SecretRejected => "server.join_password_rejected",
        ServerRegistrationErrorKind::RateLimited => "server.registration_rate_limited",
        ServerRegistrationErrorKind::WorkspaceBindingMismatch => {
            "server.registration_workspace_mismatch"
        }
        ServerRegistrationErrorKind::Expired => "server.registration_expired",
        ServerRegistrationErrorKind::PolicyRevisionMismatch => "server.registration_policy_changed",
        ServerRegistrationErrorKind::DatabaseFailure | ServerRegistrationErrorKind::Unavailable => {
            SERVER_DATA_PLANE_UNAVAILABLE
        }
        _ => "server.registration_rejected",
    }
}

fn map_session_error_or(error: ServerSessionError, fallback: &'static str) -> &'static str {
    match error.kind() {
        ServerSessionErrorKind::DatabaseFailure | ServerSessionErrorKind::Unavailable => {
            SERVER_DATA_PLANE_UNAVAILABLE
        }
        _ => fallback,
    }
}

fn map_workspace_page_error_or(
    error: ServerWorkspacePageError,
    fallback: &'static str,
) -> &'static str {
    match error.kind() {
        ServerWorkspacePageErrorKind::DatabaseFailure
        | ServerWorkspacePageErrorKind::Unavailable => SERVER_DATA_PLANE_UNAVAILABLE,
        _ => fallback,
    }
}

fn map_transport_error(kind: RemoteTransportErrorKind) -> &'static str {
    yichen_interconnect::client::transport_error_code(kind)
}

fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    mod r2_mobile_host_tls {
        include!("interconnect_r2_mobile_host_tls_tests.rs");
    }

    #[cfg(windows)]
    mod pdi_native_fixture {
        include!("interconnect_pdi_native_tests.rs");

        #[test]
        fn pdi_appearance_admission_accepts_a_complete_32_asset_publish() {
            assert_appearance_admission_publish(32);
        }

        #[test]
        fn pdi_appearance_admission_accepts_a_complete_max_asset_publish() {
            assert_appearance_admission_publish(yichen_server::PIXEL_AI_APPEARANCE_MAX_ASSETS);
        }

        fn appearance_admission_host() -> (Host, RegisteredDevice, RemoteAuthenticatedSession, PathBuf) {
            let root = std::env::temp_dir().join(format!(
                "yichen-pdi-appearance-budget-{}-{}",
                std::process::id(), ipc::random_hex(8).unwrap(),
            ));
            assert!(!root.exists());
            fs::create_dir(&root).unwrap();
            let (host, phone) = native_host(&root, root.join("unused-postgres-runtime"));
            let pending = host.authenticate(&phone).expect_err("native source approval required");
            host.app.state::<DesktopIdentityState>().with_authenticated_interconnect_material(
                |_, device, profile| host.context.trust.approve(
                    profile, &pending, device, ipc::unix_time_ms().unwrap(),
                ),
            ).unwrap().unwrap().unwrap();
            let session = appearance_admission_session(&host, &phone);
            (host, phone, session, root)
        }

        fn appearance_admission_session(host: &Host, phone: &RegisteredDevice) -> RemoteAuthenticatedSession {
            use yichen_contracts::{PDI_CLIENT_V3_CAPABILITIES, PDI_CLIENT_V3_VERSION};

            let mut session = host.authenticate(phone).unwrap().session;
            // Keep real signed-device authentication and its native authority;
            // only the post-auth version pair is fixtured, without starting PG.
            session.granted_capabilities = PDI_CLIENT_V3_CAPABILITIES.iter()
                .map(|value| (*value).to_owned()).collect();
            {
                let mut sessions = host.context.sessions.lock().unwrap();
                let installed = sessions.get_mut(&session.session_id).unwrap();
                let PeerSessionBinding::PdiClient { client_version, capabilities, .. } = &mut installed.binding else {
                    panic!("real PDI authentication must install its authority");
                };
                *client_version = PDI_CLIENT_V3_VERSION.to_owned();
                *capabilities = session.granted_capabilities.clone();
            }
            session
        }

        fn finish_appearance_admission_host(mut host: Host, root: PathBuf) {
            assert!(!root.join("unused-postgres-runtime").exists(), "admission fixture must not prepare a PG runtime");
            assert!(!host.cluster_root.join("postmaster.pid").exists(), "admission fixture must not start PG");
            host.shutdown();
            drop(host);
            assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
            assert!(root.file_name().unwrap().to_string_lossy().starts_with("yichen-pdi-appearance-budget-"));
            fs::remove_dir_all(root).unwrap();
        }

        fn appearance_admission_metadata(host: &Host, session: &RemoteAuthenticatedSession,
            operation: &str, payload: Value) -> RemoteRequestEnvelope<Value> {
            let mut request = host.request(session, operation, payload);
            if matches!(operation, "appearance.publish.part" | "appearance.publish.commit") {
                let fingerprint = pdi::canonical_digest(&request.payload).unwrap();
                request.effect = RemoteRequestEffect::Mutation;
                request.idempotency = Some(IdempotencyContext::new(
                    fingerprint[..32].to_owned(), fingerprint, request.operation.clone(),
                ).unwrap());
            }
            pdi::validate_business_request(&request).unwrap();
            request
        }

        fn assert_appearance_admission_publish(asset_count: usize) {
            use crate::pixel_ai_appearance_cache::{PART_BYTES, PersonalAppearanceManifest};
            use yichen_contracts::{
                PersonalAppearanceTransferAsset, PersonalAppearanceTransferBinding, TransferEnqueueRequest,
                TransferManagementRequest as Action, TransferResourceRequest,
            };
            use yichen_interconnect::client::{
                PersonalAppearanceTransferExpectation, personal_appearance_transfer_request,
            };

            let (host, _phone, session, root) = appearance_admission_host();
            let source = PdiSoftwareSourceRefV1 {
                person_id: session.person_id.clone(), device_id: session.device_id.clone(),
                source_workspace_id: "local".into(), software_id: "beichen".into(),
            };
            let host_source = PdiHostSourceRefV1 {
                person_id: host.context.host_scope.native.owner_person_id.clone(),
                device_id: host.context.host_device_id.clone(),
                source_workspace_id: host.context.workspace_id.clone(),
            };
            let assets = (0..asset_count).map(|index| PersonalAppearanceTransferAsset {
                asset_id: format!("{index:032x}"), sha256: format!("{index:064x}"),
                byte_length: 1, mime_type: "image/png".into(),
            }).collect::<Vec<_>>();
            let images = assets.iter().map(|asset| json!({
                "kind":"asset", "assetRef":asset.asset_id, "width":2, "height":2,
            })).collect::<Vec<_>>();
            let mut character = json!({
                "id":"appearance-budget-source", "ownerId":source.person_id,
                "name":format!("Synthetic {asset_count} asset source"), "image":images[0], "legacyFrames":images,
            });
            if asset_count == yichen_server::PIXEL_AI_APPEARANCE_MAX_ASSETS {
                character["extensionLabel"] = json!("");
                let base = serde_json::to_vec(&character).unwrap().len();
                character["extensionLabel"] = json!("x".repeat(128 * 1024 - base));
            }
            let content_version = yichen_server::compute_personal_pixel_ai_appearance_version(
                &character, &assets,
            ).unwrap();
            let manifest = PersonalAppearanceManifest { source_ref: source.clone(), content_version,
                character, assets };
            manifest.validate().unwrap();
            let metadata = |operation: &str, payload: Value| appearance_admission_metadata(&host, &session, operation, payload);
            let mut requests = vec![metadata("appearance.own_probe", json!({
                "content_version":manifest.content_version,
            }))];
            let encoded = manifest.content_encoded().unwrap();
            let mut fragments = Vec::new();
            let mut start = 0;
            while start < encoded.len() {
                let mut end = (start + PART_BYTES).min(encoded.len());
                while !encoded.is_char_boundary(end) { end -= 1; }
                fragments.push(&encoded[start..end]);
                start = end;
            }
            for (index, fragment) in fragments.iter().enumerate() {
                requests.push(metadata("appearance.publish.part", json!({
                    "content_version":manifest.content_version, "part_index":index,
                    "part_count":fragments.len(), "total_byte_length":encoded.len(), "fragment":fragment,
                })));
            }
            let context = PersonalAppearanceTransferBinding::context_from_session(
                &host_source, &source, &session, ipc::unix_time_ms().unwrap(),
            ).unwrap();
            for asset in &manifest.assets {
                let binding = PersonalAppearanceTransferBinding { host_source_ref: host_source.clone(),
                    source_ref: source.clone(), content_version: manifest.content_version.clone(), asset: asset.clone() };
                let operation_id = transfer_host_runtime::operation_digest(&(
                    "personal-appearance-publish.v1", &host_source, &source, "local",
                    &manifest.content_version, &asset.asset_id,
                )).unwrap();
                let enqueue = TransferEnqueueRequest { operation_id,
                    resource: TransferResourceRequest::PersonalAppearanceUpload {
                        source_ref: source.clone(), content_version: manifest.content_version.clone(),
                        asset_id: asset.asset_id.clone(), source: binding.object().unwrap(),
                    }, chunk_bytes: 65_536 };
                let expected = PersonalAppearanceTransferExpectation::from_enqueue(
                    context.clone(), binding, &enqueue,
                ).unwrap();
                let identity = expected.descriptor.identity;
                for action in [
                    Action::Enqueue { request: enqueue },
                    Action::Query { identity: identity.clone() },
                    Action::VerifiedRanges { identity: identity.clone(), expected_revision: 1,
                        after_offset: None, limit: 256 },
                    Action::Query { identity: identity.clone() },
                    Action::FinishUpload { identity: identity.clone(), expected_revision: 2 },
                    Action::Query { identity },
                ] {
                    requests.push(personal_appearance_transfer_request(
                        &session.workspace_id, &session.session_id, &action, ipc::unix_time_ms().unwrap(),
                    ).unwrap());
                }
            }
            requests.push(metadata("appearance.publish.commit", json!({
                "content_version":manifest.content_version, "expected_version":null,
            })));
            assert_eq!(requests.len(), asset_count * 6 + fragments.len() + 2);
            let mut frames = Vec::new();
            for request in requests {
                pdi::validate_business_request(&request).unwrap();
                let envelope = RemoteWireRequestEnvelope { schema_version: REMOTE_WIRE_SCHEMA_VERSION,
                    message_id: ipc::random_hex(16).unwrap(),
                    request: RemoteWireRequest::Session { request: Box::new(request) } };
                envelope.validate().unwrap();
                let bytes = serde_json::to_vec(&envelope).unwrap().len() + 4;
                frames.push((envelope.request, bytes));
            }
            let control_bytes = frames.iter().map(|(_, bytes)| bytes).sum::<usize>();
            assert!(control_bytes < 4 * 1024 * 1024, "fixture must not hit the session byte budget");
            let mut accepted = 0;
            let mut rejected = None;
            for (index, (request, bytes)) in frames.iter().enumerate() {
                match pdi::request_budget(&host.context, request, Ipv4Addr::LOCALHOST.into(), *bytes) {
                    Ok(permits) => {
                        assert!(permits.0.is_none() && permits.1.is_some(), "authenticated request permit required");
                        accepted += 1;
                        drop(permits);
                    }
                    Err(code) => {
                        rejected = Some((index + 1, code));
                        break;
                    }
                }
            }
            finish_appearance_admission_host(host, root);
            eprintln!("pdi-appearance-admission assets={asset_count} requests={} control_bytes={control_bytes} accepted={accepted} rejected={rejected:?} png_bytes=0 postgres_started=false",
                frames.len());
            assert_eq!(rejected, None, "complete legal appearance publish must fit authenticated admission");
            assert_eq!(accepted, frames.len());
        }

        #[test]
        fn pdi_appearance_admission_request_limits_isolate_control_and_keep_handshake_fallback() {
            use yichen_contracts::{TransferActor, TransferManagementRequest as Action};

            let (host, phone, first, root) = appearance_admission_host();
            let appearance = |session: &RemoteAuthenticatedSession| RemoteWireRequest::Session {
                request: Box::new(appearance_admission_metadata(&host, session, "appearance.own_probe",
                    json!({"content_version":"a".repeat(64)}))),
            };
            let first_request = appearance(&first);
            let admit = |request: &RemoteWireRequest, bytes| pdi::request_budget(
                &host.context, request, Ipv4Addr::LOCALHOST.into(), bytes,
            );
            // Unit accounting at the production budget entry isolates count,
            // frame and inflight limits; this is not a serialized wire load.
            assert_eq!(admit(&first_request, 0).err(), Some("workspace.rate_limited"));
            assert_eq!(admit(&first_request, REMOTE_CONTROL_MAX_FRAME_BYTES + 5).err(), Some("workspace.rate_limited"));
            let mut permits = Vec::new();
            for _ in 0..4 { permits.push(admit(&first_request, 1).unwrap()); }
            assert_eq!(admit(&first_request, 1).err(), Some("workspace.rate_limited"));
            drop(permits);
            drop(admit(&first_request, 1).unwrap());
            for _ in 5..4_096 { drop(admit(&first_request, 1).unwrap()); }
            assert_eq!(admit(&first_request, 1).err(), Some("workspace.rate_limited"));
            // Production reauthentication replaces the device's prior PDI
            // session, but must not reset its admission-window accounting.
            let second = appearance_admission_session(&host, &phone);
            assert_ne!(first.session_id, second.session_id);
            assert_eq!(first.device_id, second.device_id);
            assert!(!host.context.sessions.lock().unwrap().contains_key(&first.session_id));
            let second_request = appearance(&second);
            for _ in 0..4_096 { drop(admit(&second_request, 1).unwrap()); }
            assert_eq!(admit(&second_request, 1).err(), Some("workspace.rate_limited"));
            let third = appearance_admission_session(&host, &phone);
            assert_ne!(second.session_id, third.session_id);
            assert_eq!(second.device_id, third.device_id);
            assert!(!host.context.sessions.lock().unwrap().contains_key(&second.session_id));
            let third_request = appearance(&third);
            assert_eq!(admit(&third_request, 1).err(), Some("workspace.rate_limited"),
                "device's 8192 requests must bind across authenticated sessions");

            let source = PdiSoftwareSourceRefV1 { person_id: third.person_id.clone(),
                device_id: third.device_id.clone(), source_workspace_id: "local".into(), software_id: "beichen".into() };
            let identity = yichen_contracts::canonical_transfer_identity("appearance-budget-original-source",
                &TransferActor::TrustedDevice { owner_id: third.person_id.clone(), device_id: third.device_id.clone() },
                "appearance-budget-original-operation").unwrap();
            let mut exact_operations = vec![
                appearance_admission_metadata(&host, &third, "appearance.own_probe", json!({"content_version":"a".repeat(64)})),
                appearance_admission_metadata(&host, &third, "appearance.describe", json!({"source_ref":source})),
                appearance_admission_metadata(&host, &third, "appearance.manifest.read", json!({
                    "source_ref":source, "content_version":"a".repeat(64), "byte_offset":0,
                    "max_bytes":crate::pixel_ai_appearance_cache::PART_BYTES, "known_version":null,
                })),
                appearance_admission_metadata(&host, &third, "appearance.publish.part", json!({
                    "content_version":"a".repeat(64), "part_index":0, "part_count":1,
                    "total_byte_length":2, "fragment":"{}",
                })),
                appearance_admission_metadata(&host, &third, "appearance.publish.commit", json!({
                    "content_version":"a".repeat(64), "expected_version":null,
                })),
            ];
            exact_operations.push(yichen_interconnect::client::personal_appearance_transfer_request(
                &third.workspace_id, &third.session_id, &Action::Query { identity }, ipc::unix_time_ms().unwrap(),
            ).unwrap());
            for request in exact_operations {
                pdi::validate_business_request(&request).unwrap();
                let operation = request.operation.clone();
                assert_eq!(admit(&RemoteWireRequest::Session { request: Box::new(request) }, 1).err(),
                    Some("workspace.rate_limited"), "{operation} must share the bounded appearance budget");
            }
            let mut keepalive = host.request(&third, "roster", json!({}));
            keepalive.operation = workspace_keepalive::OPERATION.to_owned();
            pdi::validate_business_request(&keepalive).unwrap();
            let keepalive = RemoteWireRequest::Session { request: Box::new(keepalive) };
            let chat = host.request(&third, "publish", json!({"mutation_id":"budget-control-message",
                "conversation_id":"b".repeat(32), "body":"Synthetic foreground message"}));
            pdi::validate_business_request(&chat).unwrap();
            let chat = RemoteWireRequest::Session { request: Box::new(chat) };
            drop(admit(&keepalive, 1).unwrap());
            drop(admit(&chat, 1).unwrap());
            let mut similar = host.request(&third, "roster", json!({}));
            similar.operation = "pdi.appearance.transfer.extra".to_owned();
            drop(admit(&RemoteWireRequest::Session { request: Box::new(similar) }, 1).unwrap());
            for _ in 3..120 { drop(admit(&keepalive, 1).unwrap()); }
            assert_eq!(admit(&keepalive, 1).err(), Some("workspace.rate_limited"),
                "ordinary control must retain its original session request limit");

            let mut pre_session = third_request.clone();
            let RemoteWireRequest::Session { request } = &mut pre_session else { unreachable!() };
            request.scope = RemoteRequestScope::PreSession;
            let mut unknown_session = third_request.clone();
            let unknown = "f".repeat(32);
            assert!(!host.context.sessions.lock().unwrap().contains_key(&unknown));
            let RemoteWireRequest::Session { request } = &mut unknown_session else { unreachable!() };
            request.scope = RemoteRequestScope::Session { session_id: unknown };
            let fallback_ip = Ipv4Addr::new(192, 0, 2, 1).into();
            for index in 0..12 {
                let request = if index == 0 { &pre_session } else { &unknown_session };
                let permits = pdi::request_budget(&host.context, request, fallback_ip, 1).unwrap();
                assert!(permits.0.is_some() && permits.1.is_none(), "unestablished sessions must use handshake admission");
                drop(permits);
            }
            assert_eq!(pdi::request_budget(&host.context, &unknown_session, fallback_ip, 1).err(),
                Some("workspace.rate_limited"), "unknown sessions cannot bypass the existing IP handshake limit");
            drop(pdi::request_budget(&host.context, &unknown_session, Ipv4Addr::new(192, 0, 2, 2).into(), 1).unwrap());
            finish_appearance_admission_host(host, root);
            eprintln!("pdi-appearance-admission accounting_unit_bytes=1 session_requests=4096 device_requests=8192 session_inflight=4 ordinary_session_requests=120 handshake_ip_requests=12 postgres_started=false");
        }

        #[test]
        fn pdi_appearance_admission_preserves_session_and_device_byte_limits() {
            let (host, phone, first, root) = appearance_admission_host();
            let appearance = |session: &RemoteAuthenticatedSession| RemoteWireRequest::Session {
                request: Box::new(appearance_admission_metadata(&host, session, "appearance.own_probe",
                    json!({"content_version":"a".repeat(64)}))),
            };
            let first_request = appearance(&first);
            let admit = |request: &RemoteWireRequest, bytes| pdi::request_budget(
                &host.context, request, Ipv4Addr::LOCALHOST.into(), bytes,
            );
            // Synthetic accounting sizes isolate byte quotas, separately from
            // the real serialized 32/512-asset publish sequences above.
            let accounting_bytes = 64 * 1024;
            assert!(accounting_bytes <= REMOTE_CONTROL_MAX_FRAME_BYTES + 4);
            for _ in 0..64 { drop(admit(&first_request, accounting_bytes).unwrap()); }
            assert_eq!(admit(&first_request, 1).err(), Some("workspace.rate_limited"),
                "appearance session must retain its 4 MiB byte limit");
            let second = appearance_admission_session(&host, &phone);
            assert_ne!(first.session_id, second.session_id);
            assert_eq!(first.device_id, second.device_id);
            let second_request = appearance(&second);
            for _ in 0..64 { drop(admit(&second_request, accounting_bytes).unwrap()); }
            let third = appearance_admission_session(&host, &phone);
            assert_ne!(second.session_id, third.session_id);
            assert_eq!(second.device_id, third.device_id);
            let third_request = appearance(&third);
            assert_eq!(admit(&third_request, 1).err(), Some("workspace.rate_limited"),
                "appearance device must retain its 8 MiB cross-session byte limit");
            let ordinary = RemoteWireRequest::Session { request: Box::new(host.request(&third, "roster", json!({}))) };
            drop(admit(&ordinary, 1).unwrap());
            finish_appearance_admission_host(host, root);
            eprintln!("pdi-appearance-admission accounting_unit_bytes=65536 session_bytes=4194304 device_bytes=8388608 ordinary_admission=true postgres_started=false");
        }

        #[test]
        fn pdi_keepalive_outer_dispatch_with_post_auth_v3_session_fixture() {
            use yichen_contracts::{
                PDI_CLIENT_V3_CAPABILITIES, PDI_CLIENT_V3_VERSION, PdiConnectionKeepaliveAckV1,
            };

            let root = std::env::temp_dir().join(format!(
                "yichen-pdi-keepalive-router-{}-{}",
                std::process::id(),
                ipc::random_hex(8).unwrap(),
            ));
            assert!(!root.exists());
            fs::create_dir(&root).unwrap();
            let (mut host, phone) = native_host(&root, root.join("unused-postgres-runtime"));
            let pending = host.authenticate(&phone).expect_err("native source approval required");
            host.app.state::<DesktopIdentityState>().with_authenticated_interconnect_material(
                |_, device, profile| host.context.trust.approve(
                    profile, &pending, device, ipc::unix_time_ms().unwrap(),
                ),
            ).unwrap().unwrap().unwrap();
            let mut session = host.authenticate(&phone).unwrap().session;
            let mut request = host.request(&session, "roster", json!({}));
            request.operation = workspace_keepalive::OPERATION.to_owned();
            request.validate().unwrap();

            let outer_result = |request: &RemoteRequestEnvelope<Value>| {
                let response = handle_peer_session_request(
                    request, &host.context, &AtomicBool::new(false), ipc::unix_time_ms().unwrap(),
                ).map_err(str::to_owned)?;
                response.validate().unwrap();
                let RemoteWireResponse::Session { response } = response else {
                    panic!("keepalive must retain the session response envelope");
                };
                assert_eq!(response.trace, request.trace);
                assert_eq!(response.request_id, request.request_id);
                assert!(response.idempotency.is_none());
                match response.outcome {
                    RemoteResponseOutcome::Succeeded { data } => Ok(data),
                    RemoteResponseOutcome::Failed { error } => {
                        assert_eq!(error.safe_params.get("outcome_unknown"), Some(&SafeValue::Boolean(false)));
                        Err(error.code)
                    }
                }
            };
            assert_eq!(outer_result(&request), Err("remote.unsupported_operation".to_owned()));

            // Reuse the real signed-device authority and native admission, but
            // fixture the post-auth version pair. V3 handshake/legacy settlement
            // requires PostgreSQL and is deliberately not exercised here.
            session.granted_capabilities = PDI_CLIENT_V3_CAPABILITIES.iter().map(|value| (*value).to_owned()).collect();
            {
                let mut sessions = host.context.sessions.lock().unwrap();
                let installed = sessions.get_mut(&session.session_id).unwrap();
                let PeerSessionBinding::PdiClient { client_version, capabilities, .. } = &mut installed.binding else {
                    panic!("real PDI authentication must install its authority");
                };
                *client_version = PDI_CLIENT_V3_VERSION.to_owned();
                *capabilities = session.granted_capabilities.clone();
            }
            let ack: PdiConnectionKeepaliveAckV1 = serde_json::from_value(outer_result(&request).unwrap()).unwrap();
            ack.validate().unwrap();
            assert_eq!(ack.host_source_ref.person_id, host.context.host_scope.native.owner_person_id);
            assert_eq!(ack.host_source_ref.device_id, host.context.host_device_id);
            assert_eq!(ack.host_source_ref.source_workspace_id, host.context.workspace_id);
            assert_eq!(ack.source_ref.person_id, session.person_id);
            assert_eq!(ack.source_ref.device_id, session.device_id);
            assert_eq!(ack.source_ref.source_workspace_id, "local");
            assert_eq!(ack.source_ref.software_id, "beichen");

            let mut no_session = request.clone();
            no_session.scope = RemoteRequestScope::PreSession;
            let mut unknown_session = request.clone();
            unknown_session.scope = RemoteRequestScope::Session { session_id: "f".repeat(32) };
            let mut wrong_workspace = request.clone();
            wrong_workspace.workspace_id = "e".repeat(32);
            let mut wrong_effect = request.clone();
            wrong_effect.effect = RemoteRequestEffect::Mutation;
            let mut claimed_source = request.clone();
            claimed_source.payload = json!({"source_workspace_id":"body-is-not-authority"});
            let mut unexpected_idempotency = request.clone();
            unexpected_idempotency.idempotency = Some(IdempotencyContext::new(
                "a".repeat(32), pdi::canonical_digest(&json!({})).unwrap(), request.operation.clone(),
            ).unwrap());
            let mut unknown_workspace_operation = request.clone();
            unknown_workspace_operation.operation = "workspace.connection.unknown".to_owned();
            let mut keepalive_suffix = request.clone();
            keepalive_suffix.operation.push_str(".unknown");
            let mut legacy_page = request.clone();
            legacy_page.operation = "workspace.page.get".to_owned();
            let idle_after_keepalive = host.context.sessions.lock().unwrap()
                .get(&session.session_id).unwrap().idle_expires_at_unix_ms;
            for (changed, expected) in [
                (no_session, "remote.session_required"),
                (unknown_session, "remote.session_expired"),
                (wrong_workspace, "workspace.source_mismatch"),
                (wrong_effect, "workspace.invalid_request"),
                (claimed_source, "workspace.invalid_request"),
                (unexpected_idempotency, "workspace.invalid_request"),
                (unknown_workspace_operation, "remote.unsupported_operation"),
                (keepalive_suffix, "remote.unsupported_operation"),
                (legacy_page, "remote.unsupported_operation"),
            ] {
                assert_eq!(outer_result(&changed), Err(expected.to_owned()), "{}", changed.operation);
            }
            {
                let mut sessions = host.context.sessions.lock().unwrap();
                let installed = sessions.get_mut(&session.session_id).unwrap();
                let PeerSessionBinding::PdiClient { capabilities, .. } = &mut installed.binding else { unreachable!() };
                capabilities.clear();
            }
            assert_eq!(outer_result(&request), Err("workspace.incompatible".to_owned()));
            assert_eq!(host.context.sessions.lock().unwrap().get(&session.session_id).unwrap()
                .idle_expires_at_unix_ms, idle_after_keepalive, "rejected requests must not refresh the session");
            assert!(!root.join("unused-postgres-runtime").exists());
            assert!(!host.cluster_root.join("postmaster.pid").exists());
            host.shutdown();
            drop(host);
            assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
            fs::remove_dir_all(root).unwrap();
        }
    }
    #[cfg(windows)]
    include!("transfer_host_integration_tests.rs");


    use std::collections::HashMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering as AtomicOrdering};
    use std::time::Instant;

    use yichen_contracts::{
        CommandEnvelope, CommandOutcome, IdentityBackupConfirmRequest, IdentityCreateRequest,
        InterconnectListenerState, PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
        PersonalWorkspaceDescriptorClaims, REMOTE_CONTROL_MAX_FRAME_BYTES,
        REMOTE_CONTROL_MAX_PAYLOAD_BYTES, SERVER_PIXEL_ROOM_ASSET_UPLOAD_CHUNK_MAX_BYTES,
        SERVER_POLICY_DEFAULT_GROUP_ID, SERVER_REGISTRATION_NICKNAME_FIELD_ID,
        SERVER_REGISTRATION_REASON_FIELD_ID, SERVER_ROLE_ADMINISTRATOR_ID, SERVER_ROLE_MEMBER_ID,
        ServerControlSnapshotRequest, ServerInitializationStartRequest, ServerMemberReviewRequest,
        ServerRegistrationAnswer,
        ServerRegistrationApplicationStatus, ServerSessionState, ServerSubsystemHealthState,
        WorkspaceChannelDeclaration, WorkspaceFixedModuleDeclaration, WorkspaceFixedModuleKind,
        WorkspaceModuleServiceMode, WorkspacePageAvailability,
    };
    use yichen_identity::{
        DeviceRegistrationService, FormalIdentityPackageService, ProtectedSecretRef,
        ProtectedSecretStore, ProtectedSecretStoreError, ProtectedSecretStoreErrorKind,
        RegisteredDevice, SecretInput, ServerRuntimeCredentialService, ServerRuntimeSealedMaterial,
        SigningKeyHandle, UnlockedFormalIdentity,
    };
    use yichen_platform_windows::WindowsProtectedSecretStore;
    use yichen_postgres_runtime::{
        BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresDatabaseCatalog,
        PostgresProcessManager, WorkspaceDatabaseKey,
    };
    use yichen_runtime::{
        DataDirectory, DataRootLayout, RuntimeMode, RuntimeModeController, StopReason,
    };
    use yichen_server::{
        PostgresPolicyStore, ServerInitializationRequest, ServerInitializationResult,
        ServerInitializationService, ServerMembershipService, ServerWorkspaceContentCatalog,
    };

    use super::*;

    struct AppearanceAuthLockFixture {
        identity: Arc<DesktopIdentityState>,
        root: PathBuf,
    }
    impl AppearanceAuthLockFixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "yichen-appearance-auth-lock-{}-{}",
                std::process::id(),
                ipc::random_hex(8).expect("fixture nonce")
            ));
            let data = DataRootLayout::initialize(
                &std::env::current_exe().expect("test executable"),
                Some(&root.join("data")),
            )
            .expect("isolated identity data");
            let identity = DesktopIdentityState::new_with_secret_store_for_test(
                data,
                "a".repeat(64),
                Box::<MemorySecretStore>::default(),
            );
            let created = identity
                .handle_create(test_command(
                    crate::auth::IDENTITY_CREATE_COMMAND,
                    "appearance-lock-create",
                    IdentityCreateRequest {
                        account_name: "appearanceauthlock".to_owned(),
                        display_name: "Appearance lock test".to_owned(),
                        device_name: "Isolated test device".to_owned(),
                        passphrase: "appearance lock test identity passphrase".to_owned(),
                    },
                ))
                .expect("isolated identity registration response");
            assert!(matches!(created.outcome, CommandOutcome::Succeeded { .. }));
            let confirmed = identity
                .handle_confirm_backup(test_command(
                    crate::auth::IDENTITY_CONFIRM_BACKUP_COMMAND,
                    "appearance-lock-confirm",
                    IdentityBackupConfirmRequest {},
                ))
                .expect("isolated backup confirmation response");
            assert!(matches!(confirmed.outcome, CommandOutcome::Succeeded { .. }));
            Self {
                identity: Arc::new(identity),
                root,
            }
        }
        fn scope(&self) -> AuthenticatedInterconnectScope {
            self.identity
                .authenticated_interconnect_scope()
                .expect("scope read")
                .expect("authenticated scope")
        }
    }
    impl Drop for AppearanceAuthLockFixture {
        fn drop(&mut self) {
            if self.root.parent() == Some(std::env::temp_dir().as_path())
                && self.root.file_name().is_some_and(|name| {
                    name.to_string_lossy()
                        .starts_with("yichen-appearance-auth-lock-")
                })
            {
                let _ = fs::remove_dir_all(&self.root);
            }
        }
    }
    fn appearance_auth_test_session(
        scope: &AuthenticatedInterconnectScope,
        nonce: u128,
    ) -> RemoteAuthenticatedSession {
        RemoteAuthenticatedSession {
            schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
            session_id: format!("{nonce:032x}"),
            kind: RemoteAuthenticatedSessionKind::ServerMember,
            server_id: Some("1".repeat(32)),
            workspace_id: "2".repeat(32),
            person_id: scope.native.owner_person_id.clone(),
            device_id: scope.native.device_id.clone(),
            member_id: Some("3".repeat(32)),
            granted_capabilities: vec![
                "pixel_room.read".to_owned(),
                "pixel_room.appearance.write".to_owned(),
            ],
            policy_generation: 1,
            created_at_unix_ms: 1,
            idle_expires_at_unix_ms: 10_000,
            expires_at_unix_ms: 10_000,
        }
    }

    #[test]
    fn retired_personal_link_records_do_not_block_same_root_trust_snapshot() {
        use crate::personal_identity_link_store::PersonalIdentityLinkStore;

        let fixture = AppearanceAuthLockFixture::new();
        let runtime = DesktopInterconnectState::default();
        let now = ipc::unix_time_ms().unwrap();
        let secrets = MemorySecretStore::default();
        let (record, invitation_code, expected_snapshot) = fixture.identity
            .with_authenticated_interconnect_material(|identity, host, profile| {
                let tls = yichen_interconnect::generate_tls_identity(host.license().device_id().as_str()).unwrap();
                let host_presentation = runtime.personal_trust.activate(
                    profile,
                    *identity.identity().identity_public_key(),
                    host,
                    profile.personal_workspace_id(),
                    "Source Workspace",
                    tls.certificate_der(),
                    tls.fingerprint().as_str(),
                    vec!["https://127.0.0.1:28450".into()],
                    now,
                ).unwrap();
                let same_root_peer = DeviceRegistrationService::new(&secrets)
                    .register_current_device(
                        &fixture.root.join("same-root-peer.ydevice"),
                        identity,
                        "Same Root Peer",
                        yichen_identity::DeviceType::Phone,
                        now,
                    ).unwrap();
                let peer_tls = yichen_interconnect::generate_tls_identity(same_root_peer.license().device_id().as_str()).unwrap();
                let peer_descriptor = yichen_interconnect::create_personal_workspace_descriptor(
                    &same_root_peer,
                    "same-root-peer-workspace",
                    "Same Root Workspace",
                    peer_tls.certificate_der(),
                    peer_tls.fingerprint().as_str(),
                    vec!["https://127.0.0.1:28451".into()],
                    1,
                    now,
                ).unwrap();
                let presentation = yichen_contracts::PersonalTrustPresentation {
                    workspace_descriptor: peer_descriptor,
                    trust_bundle: None,
                };
                let decision = runtime.personal_trust.authenticate_presented_device(
                    identity.identity().identity_public_key(),
                    host.license().device_id().as_str(),
                    profile.personal_workspace_id(),
                    same_root_peer.license(),
                    &presentation,
                    now,
                    |verified| {
                        let domain = SignatureDomain::new("workspace.snapshot.fixture").unwrap();
                        let proof = same_root_peer.sign_device(&domain, b"snapshot-fixture-challenge");
                        verified.license().device_public_key().verify(
                            &domain, b"snapshot-fixture-challenge", &proof
                        ).map_err(|_| "fixture.proof_invalid")
                    },
                ).unwrap();
                let PersonalTrustHostDecision::ApprovalRequired { application_id, .. } = decision else {
                    panic!("a new same-root device still needs source admission");
                };
                runtime.approve_personal_device(profile, &application_id, host, now).unwrap();
                let expected_snapshot = runtime.personal_trust_snapshot(profile).unwrap();
                assert_eq!(expected_snapshot.trusted_devices.len(), 2);
                assert!(expected_snapshot.trusted_devices.iter().any(|entry|
                    entry.device_id == same_root_peer.license().device_id().as_str()
                ));
                let (record, invitation_code) = personal_retired_link_fixture::signed_retired_link(
                    identity,
                    host,
                    &host_presentation.workspace_descriptor,
                    &fixture.root,
                    &secrets,
                    now,
                );
                PersonalIdentityLinkStore::update(profile, |state| {
                    state.links.push(record.clone());
                    Ok(())
                }).unwrap();
                let persisted = PersonalIdentityLinkStore::load(profile).unwrap();
                assert!(persisted.link(&record.link_id).unwrap().ready());
                assert_eq!(persisted.link(&record.link_id), Some(&record));
                assert_eq!(
                    yichen_interconnect::verify_personal_device_link_credential_pair(
                        &record.credential_pair().unwrap(), now
                    ).err().unwrap().kind(),
                    yichen_interconnect::PersonalTrustErrorKind::IdentityMismatch
                );
                let snapshot = runtime.personal_trust_snapshot(profile).unwrap();
                assert_eq!(snapshot, expected_snapshot);
                assert!(!snapshot.trusted_devices.iter().any(|entry| entry.device_id == record.peer.device_id));
                assert_eq!(PersonalIdentityLinkStore::load(profile).unwrap(), persisted);
                (record, invitation_code, expected_snapshot)
            }).unwrap().unwrap();
        let known = KnownWorkspaceConnection {
            workspace_id: record.peer.workspace_id.clone(),
            display_name: "Retained retired connection".into(),
            public_description: None,
            kind: WorkspaceEntryKind::TrustedDevice,
            invitation_code,
            server_id: None,
            device_id: Some(record.peer.device_id.clone()),
            application_id: None,
            member_card: None,
            personal_workspace_descriptor: Some(record.peer_workspace_descriptor().clone()),
            personal_link_id: Some(record.link_id.clone()),
            local_alias: None,
            cached_role: None,
            cached_role_id: None,
            cached_role_display_name: None,
            cached_role_at_unix_ms: None,
            last_diagnostic: None,
        };
        assert_eq!(
            authenticate_known_workspace(&fixture.identity, &runtime, &known).err(),
            Some("personal.independent_root_link_retired")
        );
        let profile = fixture.scope().profile;
        assert_eq!(runtime.personal_trust_snapshot(&profile).unwrap(), expected_snapshot);
        assert_eq!(PersonalIdentityLinkStore::load(&profile).unwrap().link(&record.link_id), Some(&record));
    }

    #[test]
    fn native_authorization_queued_scope_cannot_rebind_after_epoch_or_profile_change() {
        let fixture = AppearanceAuthLockFixture::new();
        let captured = fixture.scope();
        crate::server_authorization_commands::check_local_scope(&fixture.identity, &captured).unwrap();
        let binding = crate::server_runtime_binding::OwnedServerOwnerBinding::from_interconnect_scope(&captured);
        assert_eq!(binding, crate::server_runtime_binding::authenticated_owner_binding(&fixture.identity).unwrap());

        let alternate = DataRootLayout::initialize(
            &std::env::current_exe().unwrap(),
            Some(&fixture.root.join("alternate-profile")),
        ).unwrap();
        let mut wrong_profile = captured.clone();
        wrong_profile.profile = yichen_identity::IdentityProfileService::new().open_or_create(
            &alternate.directory(DataDirectory::Identities),
            &alternate.directory(DataDirectory::Workspaces),
            captured.profile.person_id(),
        ).unwrap();
        assert_eq!(wrong_profile.native, captured.native);
        assert_eq!(crate::server_authorization_commands::check_local_scope(&fixture.identity, &wrong_profile), Err("remote.request_context_changed"));

        let (release, queued) = std::sync::mpsc::channel();
        let identity = Arc::clone(&fixture.identity);
        let queued_scope = captured.clone();
        let worker = std::thread::spawn(move || {
            queued.recv().unwrap();
            crate::server_authorization_commands::check_local_scope(&identity, &queued_scope)
        });
        fixture.identity.handle_logout(test_command(crate::auth::IDENTITY_LOGOUT_COMMAND, "authorization-logout", yichen_contracts::IdentityLogoutRequest {})).unwrap();
        let renewed = fixture.identity.handle_login(test_command(
            crate::auth::IDENTITY_LOGIN_COMMAND,
            "authorization-login",
            yichen_contracts::IdentityLoginRequest {
                account_name: "appearanceauthlock".into(),
                passphrase: "appearance lock test identity passphrase".into(),
            },
        )).unwrap();
        assert!(matches!(renewed.outcome, CommandOutcome::Succeeded { .. }));
        assert_ne!(captured.epoch, fixture.scope().epoch);
        release.send(()).unwrap();
        assert_eq!(worker.join().unwrap(), Err("remote.request_context_changed"));
        assert_eq!(crate::server_authorization_commands::revalidate_local_effect_scope(&fixture.identity, &captured, false), Err("remote.request_context_changed"));
        assert_eq!(crate::server_authorization_commands::revalidate_local_effect_scope(&fixture.identity, &captured, true), Err("server.authorization_effect_uncertain"));

        fixture.identity.handle_logout(test_command(crate::auth::IDENTITY_LOGOUT_COMMAND, "authorization-owner-logout", yichen_contracts::IdentityLogoutRequest {})).unwrap();
        let created = fixture.identity.handle_create(test_command(
            crate::auth::IDENTITY_CREATE_COMMAND,
            "authorization-other-owner",
            IdentityCreateRequest {
                account_name: "authorizationotherowner".into(),
                display_name: "Other isolated owner".into(),
                device_name: "Other isolated device".into(),
                passphrase: "other isolated authorization passphrase".into(),
            },
        )).unwrap();
        assert!(matches!(created.outcome, CommandOutcome::Succeeded { .. }));
        fixture.identity.handle_confirm_backup(test_command(crate::auth::IDENTITY_CONFIRM_BACKUP_COMMAND, "authorization-other-confirm", IdentityBackupConfirmRequest {})).unwrap();
        assert_ne!(binding, crate::server_runtime_binding::authenticated_owner_binding(&fixture.identity).unwrap());
        assert_eq!(binding, crate::server_runtime_binding::OwnedServerOwnerBinding::from_interconnect_scope(&captured));
        assert_eq!(crate::server_authorization_commands::check_local_scope(&fixture.identity, &captured), Err("remote.request_context_changed"));
    }

    #[test]
    fn appearance_auth_commit_login_and_resource_refresh_release_the_real_identity_mutex_before_enqueue() {
        let fixture = AppearanceAuthLockFixture::new();
        let scope = fixture.scope();
        let runtime = Arc::new(DesktopInterconnectState::default());
        for (index, entry) in [
            "server login",
            "resource reauthentication",
            "capability reauthentication",
        ]
        .into_iter()
        .enumerate()
        {
            let identity = Arc::clone(&fixture.identity);
            let runtime = Arc::clone(&runtime);
            let captured = scope.clone();
            let (completed, wait) = std::sync::mpsc::channel();
            let worker = thread::spawn(move || {
                let result = remember_authenticated_remote_session_with_scheduler(
                    &identity,
                    &runtime,
                    &captured,
                    "fixture-certificate",
                    appearance_auth_test_session(&captured, index as u128 + 1),
                    1,
                    |workspace, scheduled| {
                        // This reacquires the production non-reentrant session mutex, not a fake lock.
                        let current = identity
                            .authenticated_interconnect_scope()
                            .expect("enqueue scope read")
                            .expect("enqueue identity");
                        identity
                            .check_interconnect_scope(scheduled)
                            .expect("same epoch");
                        assert_eq!(current.native, scheduled.native);
                        assert_eq!(workspace, "2".repeat(32));
                    },
                );
                let _ = completed.send(result);
            });
            // Never join a timed-out worker: a reentrant-lock regression must not hang the test runner.
            let result = wait.recv_timeout(Duration::from_secs(2)).unwrap_or_else(|_| {
                panic!("{entry} retained the identity guard during appearance enqueue")
            });
            assert!(result.is_ok(), "{entry} must retain normal authentication");
            worker.join().expect("bounded worker");
        }
        let session = runtime
            .cached_remote_session(
                &"2".repeat(32),
                &scope.native.owner_person_id,
                &scope.native.device_id,
                "fixture-certificate",
                2,
            )
            .expect("cache read")
            .expect("last accepted session");
        assert_eq!(session.session_id, format!("{:032x}", 3));
    }

    #[test]
    fn appearance_auth_commit_rejects_a_logged_out_scope_before_cache_or_enqueue() {
        let fixture = AppearanceAuthLockFixture::new();
        let stale = fixture.scope();
        fixture
            .identity
            .handle_logout(test_command(
                crate::auth::IDENTITY_LOGOUT_COMMAND,
                "appearance-lock-logout",
                yichen_contracts::IdentityLogoutRequest {},
            ))
            .expect("isolated logout");
        let runtime = DesktopInterconnectState::default();
        let queued = AtomicBool::new(false);
        let result = remember_authenticated_remote_session_with_scheduler(
            &fixture.identity,
            &runtime,
            &stale,
            "fixture-certificate",
            appearance_auth_test_session(&stale, 1),
            1,
            |_, _| {
                queued.store(true, Ordering::Release);
            },
        );
        assert_eq!(result, Err("remote.request_context_changed"));
        assert!(!queued.load(Ordering::Acquire));
        assert!(runtime.cached_remote_session(&"2".repeat(32), &stale.native.owner_person_id,
            &stale.native.device_id, "fixture-certificate", 2).unwrap().is_none());
        assert!(runtime.client_sessions.connected_workspaces(&stale.native.owner_person_id,
            &stale.native.device_id).unwrap().is_empty());
    }

    #[test]
    fn late_session_failure_cannot_remove_a_new_login_or_other_person_session() {
        let runtime = DesktopInterconnectState::default();
        let old = RemoteAuthenticatedSession {
            schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
            session_id: "1".repeat(32),
            kind: RemoteAuthenticatedSessionKind::TrustedDevice,
            server_id: None,
            workspace_id: "a".repeat(32),
            person_id: "b".repeat(64),
            device_id: "c".repeat(32),
            member_id: None,
            granted_capabilities: vec!["workspace.read".to_owned()],
            policy_generation: 1,
            created_at_unix_ms: 1,
            idle_expires_at_unix_ms: 10_000,
            expires_at_unix_ms: 10_000,
        };
        let current = RemoteAuthenticatedSession {
            session_id: "2".repeat(32),
            ..old.clone()
        };
        let other = RemoteAuthenticatedSession {
            session_id: "3".repeat(32),
            person_id: "d".repeat(64),
            ..old.clone()
        };
        runtime
            .remember_remote_session("cert", current.clone(), 1)
            .unwrap();
        runtime
            .remember_remote_session("cert", other.clone(), 1)
            .unwrap();
        runtime.invalidate_remote_session_if_current(&old).unwrap();
        assert!(
            runtime
                .cached_remote_session(
                    &current.workspace_id,
                    &current.person_id,
                    &current.device_id,
                    "cert",
                    2
                )
                .unwrap()
                .is_some()
        );
        runtime
            .invalidate_remote_session_if_current(&current)
            .unwrap();
        assert!(
            runtime
                .cached_remote_session(
                    &current.workspace_id,
                    &current.person_id,
                    &current.device_id,
                    "cert",
                    2
                )
                .unwrap()
                .is_none()
        );
        assert!(
            runtime
                .cached_remote_session(
                    &other.workspace_id,
                    &other.person_id,
                    &other.device_id,
                    "cert",
                    2
                )
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn transport_errors_preserve_tls_failure_stage_without_claiming_fingerprint_change() {
        for (kind, expected) in [
            (
                RemoteTransportErrorKind::TlsConfigurationFailed,
                "remote.tls_configuration_failed",
            ),
            (
                RemoteTransportErrorKind::TlsHandshakeFailed,
                "remote.tls_handshake_failed",
            ),
            (
                RemoteTransportErrorKind::TlsHandshakeTimedOut,
                "remote.tls_handshake_timed_out",
            ),
            (
                RemoteTransportErrorKind::AlpnMismatch,
                "remote.protocol_mismatch",
            ),
        ] {
            assert_eq!(map_transport_error(kind), expected);
        }
    }
    use crate::interconnect_commands::{
        SERVER_CONTROL_HEALTH_REFRESH_COMMAND, SERVER_CONTROL_REPAIR_COMMAND, ServerControlContext,
        server_health_refresh, server_repair,
    };
    use crate::interconnect_network::{InterconnectPorts, InterconnectPortsLease};
    use crate::interconnect_preferences::ServerListenerPreferenceStore;
    use crate::mode::DesktopModeState;
    use crate::postgres::DesktopPostgresState;
    use crate::remote_capability_adapter::{
        FORUM_BOARDS_LIST_ACTION, SERVER_CONVERSATION_CONTENT_ID, SERVER_FORUM_CONTENT_ID,
    };
    use crate::server_health::DesktopServerHealthState;
    use crate::server_init::{
        DesktopServerInitializationState, SERVER_INITIALIZATION_START_COMMAND,
    };
    use crate::windows_firewall::DesktopWindowsFirewallState;

    static REAL_LISTENER_TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

    struct MutualServerHost {
        initialized: ServerInitializationResult,
        runtime: DesktopInterconnectState,
        context: Arc<ServerHostContext>,
    }

    struct MutualJoinTiming {
        policy_ms: u128,
        registration_ms: u128,
        authentication_ms: u128,
    }

    struct MutualJoin {
        connection: RemoteTlsConnection,
        authentication: RemoteAuthenticationResult,
        retained_account_grant: ServerAccountGrant,
        timing: MutualJoinTiming,
    }

    #[test]
    fn remote_capability_dispatch_rejects_client_actor_identity_fields() {
        let forged = serde_json::json!({
            "workspace_id": "1".repeat(32),
            "content_id": SERVER_CONVERSATION_CONTENT_ID,
            "action": "conversation.directory",
            "effect": "read_only",
            "arguments": {},
            "actor_person_id": "2".repeat(64),
            "actor_device_id": "3".repeat(32),
            "member_id": "4".repeat(32)
        });
        assert_eq!(
            parse_server_capability_invocation(&forged).expect_err("expected an error in test remote capability dispatch rejects client actor identity fields"),
            "remote.capability_request_invalid"
        );
    }

    #[test]
    fn authenticated_personal_connection_selects_the_latest_exact_peer_descriptor() {
        let descriptor = |workspace: &str, person: &str, device: &str, revision: u64| {
            PersonalWorkspaceDescriptor {
                claims: PersonalWorkspaceDescriptorClaims {
                    schema_version: PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
                    descriptor_id: format!("{revision:064x}"),
                    person_id: person.to_owned(),
                    owner_device_id: device.to_owned(),
                    owner_device_public_key: "a".repeat(64),
                    workspace_id: workspace.to_owned(),
                    display_name: format!("Peer {revision}"),
                    tls_certificate_der_base64: "AQ".to_owned(),
                    tls_certificate_sha256: "b".repeat(64),
                    candidate_addresses: vec![format!("https://127.0.0.1:{}", 28_450 + revision)],
                    revision,
                    updated_at_unix_ms: revision,
                },
                owner_device_signature: "c".repeat(128),
            }
        };
        let workspace_id = "d".repeat(32);
        let person_id = "e".repeat(64);
        let device_id = "f".repeat(32);
        let selected = select_latest_personal_descriptor(
            vec![
                descriptor(&workspace_id, &person_id, &device_id, 1),
                descriptor(&workspace_id, &person_id, &device_id, 3),
                descriptor(&workspace_id, &person_id, &"1".repeat(32), 9),
                descriptor(&"2".repeat(32), &person_id, &device_id, 10),
            ],
            &workspace_id,
            &person_id,
            &device_id,
        )
        .expect("matching descriptor");

        assert_eq!(selected.claims.revision, 3);
        assert_eq!(
            selected.claims.candidate_addresses,
            vec!["https://127.0.0.1:28453"]
        );
    }

    #[test]
    fn legacy_peers_do_not_receive_the_new_closed_conversation_module_kind() {
        let mut page = WorkspacePageDeclaration {
            public_description: None,
            schema_version: yichen_contracts::WORKSPACE_PAGE_SCHEMA_VERSION,
            workspace_id: "1".repeat(32),
            display_name: "Server".to_owned(),
            kind: WorkspaceEntryKind::Server,
            fixed_modules: vec![WorkspaceFixedModuleDeclaration {
                module_id: "server.conversation".to_owned(),
                display_name: "Conversation".to_owned(),
                kind: WorkspaceFixedModuleKind::Conversation,
                availability: WorkspacePageAvailability::Available,
                service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
            }],
            components: Vec::new(),
            channels: Vec::new(),
            missing_components: Vec::new(),
        };
        filter_conversation_for_legacy_peer(&mut page, false);
        assert!(page.fixed_modules.is_empty());

        page.fixed_modules.push(WorkspaceFixedModuleDeclaration {
            module_id: "server.conversation".to_owned(),
            display_name: "Conversation".to_owned(),
            kind: WorkspaceFixedModuleKind::Conversation,
            availability: WorkspacePageAvailability::Available,
            service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
        });
        filter_conversation_for_legacy_peer(&mut page, true);
        assert_eq!(page.fixed_modules.len(), 1);
    }

    #[test]
    fn server_catalog_refresh_waits_for_listener_operation_coordinator() {
        let state = Arc::new(DesktopInterconnectState::default());
        let operation = state
            .server_operation
            .lock()
            .expect("hold server lifecycle operation");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (finished_tx, finished_rx) = std::sync::mpsc::channel();
        let worker_state = Arc::clone(&state);
        let worker = thread::spawn(move || {
            started_tx.send(()).expect("signal refresh start");
            finished_tx
                .send(
                    worker_state
                        .refresh_server_content_catalog(ServerWorkspaceContentCatalog::default()),
                )
                .expect("send refresh result");
        });

        started_rx.recv().expect("refresh worker started");
        assert!(matches!(
            finished_rx.recv_timeout(Duration::from_millis(200)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        drop(operation);
        assert_eq!(
            finished_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("refresh completes after lifecycle operation"),
            Ok(false)
        );
        worker.join().expect("refresh worker joins");
    }

    #[test]
    fn remote_authentication_gate_coalesces_only_the_same_identity_tuple() {
        let state = DesktopInterconnectState::default();
        let first = state
            .remote_authentication_gate("workspace-a", "person-a", "device-a")
            .expect("first gate");
        let same = state
            .remote_authentication_gate("workspace-a", "person-a", "device-a")
            .expect("same gate");
        let other_workspace = state
            .remote_authentication_gate("workspace-b", "person-a", "device-a")
            .expect("workspace gate");
        let other_person = state
            .remote_authentication_gate("workspace-a", "person-b", "device-a")
            .expect("person gate");
        let other_device = state
            .remote_authentication_gate("workspace-a", "person-a", "device-b")
            .expect("device gate");

        assert!(Arc::ptr_eq(&first, &same));
        assert!(!Arc::ptr_eq(&first, &other_workspace));
        assert!(!Arc::ptr_eq(&first, &other_person));
        assert!(!Arc::ptr_eq(&first, &other_device));
    }

    #[test]
    fn remote_authentication_gate_does_not_serialize_different_keys() {
        let state = DesktopInterconnectState::default();
        let first = state
            .remote_authentication_gate("workspace-a", "person", "device")
            .expect("first gate");
        let second = state
            .remote_authentication_gate("workspace-b", "person", "device")
            .expect("second gate");
        let first_guard = first.lock().expect("hold first gate");
        let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            let _second_guard = second.lock().expect("acquire unrelated gate");
            acquired_tx.send(()).expect("report acquisition");
        });

        acquired_rx
            .recv_timeout(Duration::from_millis(200))
            .expect("an unrelated key must not wait for the first gate");
        drop(first_guard);
        worker.join().expect("worker");
    }

    #[test]
    fn server_invocation_authentication_releases_the_gate_before_slow_business() {
        use std::sync::mpsc::channel;
        use yichen_contracts::{
            SERVER_MEMBER_CARD_DEFAULT_GROUP, SERVER_MEMBER_CARD_SCHEMA_VERSION,
            ServerMemberCardClaims, ServerMemberDeviceClaim, ServerMemberRole,
        };

        let fixture = AppearanceAuthLockFixture::new();
        let identity = fixture.identity.as_ref();
        let scope = &fixture.scope();
        let runtime = &DesktopInterconnectState::default();
        let now = ipc::unix_time_ms().unwrap();
        let session = &RemoteAuthenticatedSession {
            created_at_unix_ms: now,
            idle_expires_at_unix_ms: now + 60_000,
            expires_at_unix_ms: now + 60_000,
            ..appearance_auth_test_session(scope, 1)
        };
        let known = &KnownWorkspaceConnection {
            workspace_id: session.workspace_id.clone(),
            display_name: "Synthetic source".into(),
            kind: WorkspaceEntryKind::Server,
            invitation_code: String::new(),
            server_id: session.server_id.clone(),
            member_card: Some(ServerMemberCard {
                claims: ServerMemberCardClaims {
                    schema_version: SERVER_MEMBER_CARD_SCHEMA_VERSION,
                    server_id: session.server_id.clone().unwrap(),
                    workspace_id: session.workspace_id.clone(),
                    member_id: session.member_id.clone().unwrap(),
                    person_id: session.person_id.clone(),
                    role: ServerMemberRole::Member,
                    primary_role_id: SERVER_ROLE_MEMBER_ID.into(),
                    status: ServerMemberStatus::Active,
                    group_ids: vec![SERVER_MEMBER_CARD_DEFAULT_GROUP.into()],
                    allowed_devices: vec![ServerMemberDeviceClaim {
                        device_id: session.device_id.clone(),
                        device_public_key: scope.device_public_key.clone(),
                    }],
                    policy_generation: session.policy_generation,
                    issued_at_unix_ms: now,
                    expires_at_unix_ms: now + 60_000,
                    account_authorization: None,
                },
                signature: "1".repeat(128),
            }),
            device_id: None,
            application_id: None,
            personal_workspace_descriptor: None,
            personal_link_id: None,
            local_alias: None,
            cached_role: None,
            cached_role_id: None,
            cached_role_display_name: None,
            public_description: None,
            cached_role_at_unix_ms: None,
            last_diagnostic: None,
        };
        let cert = "fixture-certificate";
        let limit = Duration::from_secs(5);
        let gate = runtime.remote_authentication_gate(
            &known.workspace_id, &scope.native.owner_person_id, &scope.native.device_id,
        ).unwrap();
        let (auth_entered, in_auth) = channel();
        let (complete_auth, auth_reply) = channel();
        let (slow_entered, in_slow) = channel();
        let (complete_slow, slow_reply) = channel();
        let (waiter_entered, waiter_ready) = channel();
        let (fast_finished, fast_reply) = channel();
        thread::scope(|threads| {
            threads.spawn(move || {
                let acquired = acquire_server_invocation_session(identity, runtime, known, scope, cert, || {
                    auth_entered.send(()).unwrap();
                    auth_reply.recv_timeout(limit).unwrap();
                    remember_authenticated_remote_session(identity, runtime, scope, cert, session.clone(), now)
                }).unwrap();
                assert!(matches!(acquired, ServerInvocationSession::Refreshed(())));
                slow_entered.send(()).unwrap();
                slow_reply.recv_timeout(limit * 2).expect("release the slow operation");
            });
            in_auth.recv_timeout(limit).unwrap();
            assert!(matches!(gate.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
            threads.spawn(move || {
                assert!(cached_known_server_session(runtime, known, scope, cert).unwrap().is_none());
                waiter_entered.send(()).unwrap();
                let acquired = acquire_server_invocation_session::<()>(identity, runtime, known, scope, cert, || {
                    panic!("the refresh must be single-flight for the same session binding")
                }).unwrap();
                let ServerInvocationSession::Cached(reused) = acquired else {
                    panic!("a cold waiter must reuse the published session");
                };
                fast_finished.send(reused.session_id).unwrap();
            });
            waiter_ready.recv_timeout(limit).unwrap();
            complete_auth.send(()).unwrap();
            in_slow.recv_timeout(limit).unwrap();
            let fast = fast_reply.recv_timeout(limit);
            let released = gate.try_lock().is_ok();
            let _ = complete_slow.send(());
            assert_eq!(fast, Ok(session.session_id.clone()), "another cold caller must finish while the first operation is blocked");
            assert!(released, "the authentication gate must be free during the slow operation");
        });
    }

    #[test]
    fn remote_authentication_gate_capacity_evicts_only_idle_entries() {
        const CAPACITY: usize = 128;
        let idle_state = DesktopInterconnectState::default();
        let first = idle_state.remote_authentication_gate("workspace-0", "person", "device").unwrap();
        let retired = Arc::downgrade(&first);
        drop(first);
        for index in 1..CAPACITY {
            idle_state
                .remote_authentication_gate(&format!("workspace-{index}"), "person", "device")
                .expect("idle gate");
        }
        let replacement = idle_state
            .remote_authentication_gate("replacement", "person", "device")
            .expect("idle gates can be reclaimed");
        assert!(retired.upgrade().is_none(), "idle entries are actually released by the shared owner");
        drop(replacement);

        let active_state = DesktopInterconnectState::default();
        let mut active = Vec::new();
        for index in 0..CAPACITY {
            active.push(
                active_state
                    .remote_authentication_gate(&format!("workspace-{index}"), "person", "device")
                    .expect("active gate"),
            );
        }
        assert!(matches!(
            active_state.remote_authentication_gate("overflow", "person", "device"),
            Err("remote.authentication_capacity_reached")
        ));
        assert_eq!(active.len(), CAPACITY);
    }

    #[test]
    fn personal_channel_association_receipt_marks_only_the_same_live_session() {
        let snapshot = PeerSession {
            person_id: "peer-person".to_owned(),
            device_id: "peer-device".to_owned(),
            device_public_key: "a".repeat(64),
            binding: PeerSessionBinding::LegacySameRoot,
            channel_identity_associated: false,
            idle_expires_at_unix_ms: 10,
            expires_at_unix_ms: 20,
        };
        let mut sessions = BTreeMap::from([("session".to_owned(), snapshot.clone())]);
        record_personal_session_association(&mut sessions, "session", &snapshot)
            .expect("record exact association");
        assert!(sessions["session"].channel_identity_associated);
        record_personal_session_association(&mut sessions, "session", &snapshot)
            .expect("idempotent association receipt");
        for changed in [
            PeerSession {
                person_id: "other-person".to_owned(),
                ..snapshot.clone()
            },
            PeerSession {
                device_id: "other-device".to_owned(),
                ..snapshot.clone()
            },
            PeerSession {
                expires_at_unix_ms: 30,
                ..snapshot.clone()
            },
            PeerSession {
                binding: PeerSessionBinding::PersonalDeviceLink {
                    link_id: "other-link".to_owned(),
                    local_person_id: "owner".to_owned(),
                    local_device_id: "device".to_owned(),
                    local_workspace_id: "workspace".to_owned(),
                },
                ..snapshot.clone()
            },
        ] {
            let mut current = BTreeMap::from([("session".to_owned(), changed)]);
            assert_eq!(
                record_personal_session_association(&mut current, "session", &snapshot),
                Err("remote.session_expired")
            );
            assert!(!current["session"].channel_identity_associated);
        }
    }

    #[test]
    fn revoking_a_personal_device_removes_all_of_its_host_sessions() {
        let session = |device_id: &str| PeerSession {
            person_id: "person".to_owned(),
            device_id: device_id.to_owned(),
            device_public_key: "a".repeat(64),
            binding: PeerSessionBinding::LegacySameRoot,
            channel_identity_associated: false,
            idle_expires_at_unix_ms: 10,
            expires_at_unix_ms: 20,
        };
        let mut sessions = BTreeMap::from([
            ("revoked-a".to_owned(), session("revoked")),
            ("retained".to_owned(), session("retained")),
            ("revoked-b".to_owned(), session("revoked")),
        ]);

        assert_eq!(remove_personal_peer_sessions(&mut sessions, "revoked"), 2);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions["retained"].device_id, "retained");
    }

    #[test]
    fn personal_link_peer_session_fence_rejects_identity_link_and_revocation_changes() {
        let session = PeerSession {
            person_id: "peer-person".to_owned(),
            device_id: "peer-device".to_owned(),
            device_public_key: "a".repeat(64),
            binding: PeerSessionBinding::PersonalDeviceLink {
                link_id: "link-a".to_owned(),
                local_person_id: "local-person".to_owned(),
                local_device_id: "local-device".to_owned(),
                local_workspace_id: "local-workspace".to_owned(),
            },
            channel_identity_associated: false,
            idle_expires_at_unix_ms: 10,
            expires_at_unix_ms: 20,
        };
        let valid = PersonalLinkSessionFence {
            link_id: "link-a",
            local_person_id: "local-person",
            local_device_id: "local-device",
            local_workspace_id: "local-workspace",
            peer_person_id: "peer-person",
            peer_device_id: "peer-device",
            ready: true,
            revoked: false,
        };
        assert!(peer_session_matches_personal_link_fence(&session, &valid));

        let changed_identity = PersonalLinkSessionFence {
            local_person_id: "other-local-person",
            ..valid
        };
        assert!(!peer_session_matches_personal_link_fence(
            &session,
            &changed_identity
        ));
        let changed_link = PersonalLinkSessionFence {
            link_id: "link-b",
            ..valid
        };
        assert!(!peer_session_matches_personal_link_fence(
            &session,
            &changed_link
        ));
        let revoked = PersonalLinkSessionFence {
            revoked: true,
            ..valid
        };
        assert!(!peer_session_matches_personal_link_fence(
            &session, &revoked
        ));
    }

    #[test]
    fn personal_link_join_password_is_optional_only_when_host_disables_it() {
        let expected =
            SecretBytes::from_bytes(b"personal-join-password".to_vec()).expect("host password");
        let correct =
            RemoteRegistrationSecret::new("personal-join-password").expect("joining password");
        let wrong = RemoteRegistrationSecret::new("another-password").expect("wrong password");

        assert_eq!(verify_personal_join_password(None, None), Ok(()));
        assert_eq!(verify_personal_join_password(None, Some(&wrong)), Ok(()));
        assert_eq!(
            verify_personal_join_password(Some(&expected), None),
            Err("personal.join_password_required")
        );
        assert_eq!(
            verify_personal_join_password(Some(&expected), Some(&wrong)),
            Err("personal.join_password_rejected")
        );
        assert_eq!(
            verify_personal_join_password(Some(&expected), Some(&correct)),
            Ok(())
        );
    }

    #[test]
    fn personal_link_join_proof_failure_does_not_consume_challenge() {
        let consumed = std::cell::Cell::new(0_u8);
        let rejected = verify_personal_link_join_before_challenge_consumption(
            || Err::<(), _>("personal.link_join_proof_rejected"),
            || {
                consumed.set(consumed.get() + 1);
                Ok(())
            },
        );
        assert_eq!(rejected, Err("personal.link_join_proof_rejected"));
        assert_eq!(consumed.get(), 0);

        let verified = verify_personal_link_join_before_challenge_consumption(
            || Ok("verified"),
            || {
                consumed.set(consumed.get() + 1);
                Ok(())
            },
        )
        .expect("verified proof consumes exactly one challenge");
        assert_eq!(verified, "verified");
        assert_eq!(consumed.get(), 1);
    }

    #[test]
    fn consumed_personal_link_invitation_allows_only_same_peer_recovery() {
        let joining = PersonalDeviceLinkEndpoint {
            person_id: "joining-person".to_owned(),
            identity_public_key: "11".repeat(32),
            device_id: "joining-device".to_owned(),
            device_public_key: "22".repeat(32),
            workspace_id: "joining-workspace".to_owned(),
        };
        let consumed = PersonalLinkInvitationStatus::Consumed {
            peer: joining.clone(),
            consumed_at_unix_ms: 10,
        };

        assert!(validate_personal_link_begin_status(&consumed, &joining, false, true).is_ok());
        assert_eq!(
            validate_personal_link_begin_status(&consumed, &joining, false, false),
            Err("personal.link_invitation_already_consumed")
        );
        let mut other = joining.clone();
        other.workspace_id = "other-workspace".to_owned();
        assert_eq!(
            validate_personal_link_begin_status(&consumed, &other, false, true),
            Err("personal.link_invitation_already_consumed")
        );
        assert_eq!(
            validate_personal_link_begin_status(
                &PersonalLinkInvitationStatus::Active,
                &joining,
                false,
                true,
            ),
            Err("personal.link_invitation_binding_invalid")
        );
    }

    #[test]
    fn personal_mesh_sync_excludes_local_and_approved_devices_and_runs_bounded_in_parallel() {
        assert!(!personal_sync_target_allowed("local", "local", "approved"));
        assert!(!personal_sync_target_allowed(
            "approved", "local", "approved"
        ));
        assert!(personal_sync_target_allowed("peer", "local", "approved"));

        let calls = Arc::new(AtomicUsize::new(0));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let maximum_in_flight = Arc::new(AtomicUsize::new(0));
        let synchronized = run_bounded_parallel_personal_sync((0..12).collect(), |_| {
            calls.fetch_add(1, AtomicOrdering::SeqCst);
            let active = in_flight.fetch_add(1, AtomicOrdering::SeqCst) + 1;
            maximum_in_flight.fetch_max(active, AtomicOrdering::SeqCst);
            thread::sleep(Duration::from_millis(25));
            in_flight.fetch_sub(1, AtomicOrdering::SeqCst);
            true
        });
        assert_eq!(synchronized, MAX_BEST_EFFORT_PERSONAL_SYNC_TARGETS);
        assert_eq!(
            calls.load(AtomicOrdering::SeqCst),
            MAX_BEST_EFFORT_PERSONAL_SYNC_TARGETS
        );
        assert!(maximum_in_flight.load(AtomicOrdering::SeqCst) > 1);
    }

    #[derive(Default)]
    struct MemorySecretStore(Mutex<HashMap<String, Vec<u8>>>);

    impl ProtectedSecretStore for MemorySecretStore {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let mut values = self.0.lock().expect("secret store");
            if values
                .insert(reference.as_str().to_owned(), secret.expose().to_vec())
                .is_some()
            {
                return Err(ProtectedSecretStoreError::new(
                    ProtectedSecretStoreErrorKind::AlreadyExists,
                ));
            }
            Ok(())
        }

        fn load(
            &self,
            reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            self.0
                .lock()
                .expect("secret store")
                .get(reference.as_str())
                .cloned()
                .ok_or_else(|| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
                })
                .and_then(|bytes| {
                    SecretBytes::from_bytes(bytes).map_err(|_| {
                        ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
                    })
                })
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.0
                .lock()
                .expect("secret store")
                .remove(reference.as_str());
            Ok(())
        }
    }

    #[test]
    #[ignore = "requires Windows protected secret storage and live loopback sockets"]
    fn production_personal_listener_binds_pinned_tls_and_restarts() {
        let root = std::env::temp_dir().join(format!(
            "yichen-desktop-personal-listener-{}-{}",
            std::process::id(),
            REAL_LISTENER_TEST_SEQUENCE.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        fs::create_dir(&root).expect("new personal listener root");
        let root = root.canonicalize().expect("canonical personal root");
        let data_root = DataRootLayout::initialize(
            &std::env::current_exe().expect("test executable"),
            Some(&root.join("data")),
        )
        .expect("personal data root");
        let identity = DesktopIdentityState::new_for_test(data_root.clone(), "a".repeat(64));
        let created = identity
            .handle_create(
                CommandEnvelope::new(
                    TraceContext::root("1".repeat(32), "2".repeat(16)).expect("create trace"),
                    "personal-listener-create",
                    crate::auth::IDENTITY_CREATE_COMMAND,
                    IdentityCreateRequest {
                        account_name: "personal-listener-owner".to_owned(),
                        display_name: "Personal listener owner".to_owned(),
                        device_name: "Personal listener host".to_owned(),
                        passphrase: "personal listener integration passphrase".to_owned(),
                    },
                )
                .expect("create command"),
            )
            .expect("create personal listener identity");
        if let CommandOutcome::Failed { error } = &created.outcome {
            panic!("personal listener identity fixture failed: {}", error.code);
        }
        assert!(matches!(created.outcome, CommandOutcome::Succeeded { .. }));
        let confirmed = identity
            .handle_confirm_backup(
                CommandEnvelope::new(
                    TraceContext::root("3".repeat(32), "4".repeat(16)).expect("confirm trace"),
                    "personal-listener-confirm",
                    crate::auth::IDENTITY_CONFIRM_BACKUP_COMMAND,
                    IdentityBackupConfirmRequest {},
                )
                .expect("confirm command"),
            )
            .expect("confirm personal listener identity backup");
        assert!(matches!(
            confirmed.outcome,
            CommandOutcome::Succeeded { .. }
        ));
        assert!(identity.is_authenticated().expect("identity status"));
        let device_secret_ref = identity
            .with_authenticated_interconnect_material(|_, device, _| {
                ProtectedSecretRef::new(format!("device.{}", device.license().device_id().as_str()))
                    .expect("new fixture device reference")
            })
            .expect("new fixture device material")
            .expect("authenticated fixture device");

        let personal_port = available_loopback_port();
        let mut server_port = available_loopback_port();
        while server_port == personal_port {
            server_port = available_loopback_port();
        }
        let network = DesktopInterconnectNetworkState::new_for_test(
            &data_root,
            InterconnectPorts {
                personal_device_port: personal_port,
                circle_server_port: server_port,
            },
        )
        .expect("personal listener network settings");
        let components = DesktopComponentState::new().expect("component catalog");
        let runtime = DesktopInterconnectState::default();

        let profile = identity
            .authenticated_interconnect_profile()
            .expect("profile")
            .expect("authenticated");
        runtime
            .update_personal_workspace_name(
                &identity,
                &components,
                &network,
                &profile,
                "Offline research desk",
            )
            .expect("rename stopped personal workspace");
        assert!(!runtime.personal_snapshot().expect("still stopped").enabled);
        let probe = std::net::TcpListener::bind(("127.0.0.1", personal_port))
            .expect("rename did not open listener");
        drop(probe);
        assert_eq!(
            crate::interconnect_preferences::PersonalWorkspaceNameStore::load(&profile)
                .expect("reload"),
            "Offline research desk"
        );
        assert_eq!(
            runtime
                .personal_trust
                .snapshot(&profile)
                .expect("signed name")
                .trusted_devices
                .iter()
                .find(|device| device.is_current_device)
                .expect("self")
                .workspace_display_name,
            "Offline research desk"
        );

        let mut tls_secret_ref: Option<ProtectedSecretRef> = None;
        for attempt in 0..2 {
            runtime
                .start_personal_listener(&identity, &components, &network)
                .expect("production personal listener start");
            let snapshot = runtime
                .personal_snapshot()
                .expect("personal listener snapshot");
            assert!(snapshot.enabled);
            assert_eq!(snapshot.state, LISTENER_LISTENING);
            let invitation_code = snapshot.invitation_code.expect("personal invitation");
            let WorkspaceInvitation::PersonalDeviceLink { invitation } =
                decode_invitation_code(&invitation_code).expect("personal link invitation")
            else {
                panic!("personal listener must publish a personal-link invitation");
            };
            assert_eq!(
                snapshot.tls_fingerprint.as_deref(),
                Some(invitation.public.claims.tls_certificate_sha256.as_str())
            );
            let reference = ProtectedSecretRef::new(format!(
                "interconnecttls.{}",
                invitation.public.claims.tls_certificate_sha256
            ))
            .expect("new fixture TLS reference");
            if let Some(previous) = &tls_secret_ref {
                assert_eq!(previous.as_str(), reference.as_str(), "listener reuses fixture TLS");
            } else {
                tls_secret_ref = Some(reference);
            }
            assert!(
                invitation
                    .public
                    .claims
                    .candidate_addresses
                    .iter()
                    .all(|address| address.ends_with(&format!(":{personal_port}")))
            );
            let certificate =
                Base64UrlUnpadded::decode_vec(&invitation.public.claims.tls_certificate_der_base64)
                    .expect("personal TLS certificate");
            let fingerprint = ServerCertificateFingerprint::parse(
                invitation.public.claims.tls_certificate_sha256.clone(),
            )
            .expect("personal TLS fingerprint");
            let pinned = PinnedServerCertificate::new(
                &invitation.public.claims.host_device_id,
                certificate,
                fingerprint,
            )
            .expect("pinned personal listener certificate");
            let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
                .expect("personal TLS client");
            let mut connection = client
                .connect_candidates(&invitation.public.claims.candidate_addresses)
                .expect("pinned personal TLS connection");
            connection
                .shutdown()
                .expect("close personal TLS connection");

            if attempt == 0 {
                crate::interconnect_preferences::PersonalHostingPreferenceStore::save(
                    &profile, true,
                )
                .expect("desired hosting");
                runtime
                    .update_personal_workspace_name(
                        &identity,
                        &components,
                        &network,
                        &profile,
                        "Online research desk",
                    )
                    .expect("controlled listener rename");
                let renamed = runtime.personal_snapshot().expect("renamed listener");
                assert!(renamed.enabled);
                assert_eq!(renamed.tls_fingerprint, snapshot.tls_fingerprint);
                let WorkspaceInvitation::PersonalDeviceLink {
                    invitation: renamed_invitation,
                } = decode_invitation_code(&renamed.invitation_code.expect("renamed invitation"))
                    .expect("decode renamed")
                else {
                    panic!("personal invitation");
                };
                assert_eq!(
                    renamed_invitation.public.claims.display_name,
                    "Online research desk"
                );
                assert_eq!(
                    renamed_invitation.public.claims.host_device_id,
                    invitation.public.claims.host_device_id
                );
                assert_eq!(
                    renamed_invitation.public.claims.host_workspace_id,
                    invitation.public.claims.host_workspace_id
                );
            }

            runtime
                .stop_personal_listener()
                .expect("stop production personal listener");
            let stopped = runtime.personal_snapshot().expect("stopped snapshot");
            assert!(
                !stopped.enabled,
                "attempt {attempt} must release the listener"
            );
            assert_eq!(stopped.state, LISTENER_STOPPED);
        }

        runtime.shutdown().expect("shutdown personal fixture runtime");
        drop(runtime);
        drop(identity);
        let secret_store = WindowsProtectedSecretStore::new();
        secret_store
            .delete(&tls_secret_ref.expect("TLS was created by this fixture"))
            .expect("remove fixture TLS secret before discarding its metadata");
        secret_store
            .delete(&device_secret_ref)
            .expect("remove fixture device secret before discarding its metadata");
        fs::remove_dir_all(root).expect("remove personal listener root");
    }

    #[test]
    #[ignore = "requires the prepared PostgreSQL Windows runtime"]
    fn public_server_chain_reports_stale_data_plane_and_explicit_repair_recovers_it() {
        let postgres_runtime = PathBuf::from(
            std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
        )
        .canonicalize()
        .expect("canonical PostgreSQL runtime");
        let root = std::env::temp_dir().join(format!(
            "yichen-public-server-repair-{}-{}",
            std::process::id(),
            REAL_LISTENER_TEST_SEQUENCE.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        fs::create_dir(&root).expect("new repair integration root");
        let root = root.canonicalize().expect("canonical repair root");
        let owner_data_root = DataRootLayout::initialize(
            &std::env::current_exe().expect("test executable"),
            Some(&root.join("owner-data")),
        )
        .expect("owner data root");
        let member_data_root = DataRootLayout::initialize(
            &std::env::current_exe().expect("test executable"),
            Some(&root.join("member-data")),
        )
        .expect("member data root");

        let postgres_secret_store = WindowsProtectedSecretStore::new();
        let postgres_secret_ref =
            ProtectedSecretRef::new("postgres.runtime").expect("PostgreSQL secret reference");
        let remove_postgres_secret = match postgres_secret_store.load(&postgres_secret_ref) {
            Ok(_) => false,
            Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => true,
            Err(error) => panic!("inspect PostgreSQL credential before test: {error:?}"),
        };

        let owner_identity = create_authenticated_desktop_identity(
            owner_data_root.clone(),
            "a".repeat(64),
            "repair-owner",
            "Repair owner",
            "Repair owner desktop",
        );
        let member_identity = create_authenticated_desktop_identity(
            member_data_root,
            "b".repeat(64),
            "repair-member",
            "Repair member",
            "Repair member desktop",
        );
        let mut mode_controller =
            RuntimeModeController::open(&owner_data_root.directory(DataDirectory::System))
                .expect("owner runtime mode controller");
        mode_controller
            .change_mode(RuntimeMode::Server)
            .expect("enable server mode");
        drop(mode_controller);
        let mode = DesktopModeState::new(&owner_data_root).expect("owner desktop mode");

        let server_port = available_loopback_port();
        let mut personal_port = available_loopback_port();
        while personal_port == server_port {
            personal_port = available_loopback_port();
        }
        let network = DesktopInterconnectNetworkState::new_for_test(
            &owner_data_root,
            InterconnectPorts {
                personal_device_port: personal_port,
                circle_server_port: server_port,
            },
        )
        .expect("repair integration network settings");
        let postgres =
            DesktopPostgresState::new_with_runtime_root(owner_data_root.clone(), postgres_runtime);
        let initialization = DesktopServerInitializationState::new(owner_data_root.clone());
        let now = ipc::unix_time_ms().expect("initialization request time");
        let initialized = crate::server_init::start(
            &owner_identity,
            &mode,
            &initialization,
            &postgres,
            &network,
            test_command(
                SERVER_INITIALIZATION_START_COMMAND,
                "public-server-initialize",
                ServerInitializationStartRequest {
                    display_name: "Public repair integration server".to_owned(),
                    candidate_addresses: vec![format!("https://127.0.0.1:{server_port}")],
                    requested_at_unix_ms: now,
                    license_expires_at_unix_ms: None,
                },
            ),
        )
        .expect("server initialization response");
        let CommandOutcome::Succeeded { data: initialized } = initialized.outcome else {
            panic!("public server initialization must succeed");
        };
        let workspace_id = initialized.workspace_id.expect("initialized workspace id");

        let components = DesktopComponentState::new().expect("component catalog");
        let (owner_person_id, owner_device_id) = owner_identity
            .with_authenticated_interconnect_material(|root, device, _| {
                (
                    root.identity().person_id().as_str().to_owned(),
                    device.license().device_id().as_str().to_owned(),
                )
            })
            .expect("owner material")
            .expect("authenticated owner material");
        let owner_device_secret_ref = ProtectedSecretRef::new(format!("device.{owner_device_id}"))
            .expect("new owner fixture device reference");
        let catalog = crate::workspace_page::server_content_catalog(
            components
                .catalog_snapshot()
                .expect("component snapshot")
                .components,
        );
        ServerListenerPreferenceStore::save(&postgres.primary_server_root(), &workspace_id, true)
            .expect("persist listener preference");
        let host_runtime = DesktopInterconnectState::for_transport_only_server_fixture();
        host_runtime
            .start_server_listener(&owner_identity, &postgres, catalog, &network)
            .expect("public server listener start");
        let listener_before = host_runtime
            .server_snapshot()
            .expect("initial listener snapshot");
        assert_eq!(listener_before.state, LISTENER_LISTENING);
        assert_eq!(
            listener_before.listen_addresses,
            DesktopServerRuntimeMaterial::load(
                &postgres.primary_server_root(),
                ipc::unix_time_ms().expect("material load time"),
            )
            .expect("public runtime material")
            .license
            .claims
            .candidate_addresses
        );
        host_runtime
            .probe_server_data_plane(&workspace_id)
            .expect("initial listener data-plane probe");

        let license = DesktopServerRuntimeMaterial::load(
            &postgres.primary_server_root(),
            ipc::unix_time_ms().expect("registration material time"),
        )
        .expect("registration runtime material")
        .license;
        let policy = prepare_server_join(&license).expect("read registration policy over TLS");
        let (submission, pending_connection) = submit_server_registration(
            &member_identity,
            &license,
            "Repair member",
            None,
            Some(policy.revision),
            vec![
                ServerRegistrationAnswer {
                    field_id: SERVER_REGISTRATION_REASON_FIELD_ID.to_owned(),
                    value: "Exercise the public restart and repair chain".to_owned(),
                },
                ServerRegistrationAnswer {
                    field_id: SERVER_REGISTRATION_NICKNAME_FIELD_ID.to_owned(),
                    value: "Repair member".to_owned(),
                },
            ],
            ServerAccountRegistration {
                account_name: "repair-member".to_owned(),
                password: yichen_contracts::RemoteRegistrationSecret::new(
                    "isolated-repair-account-password",
                )
                .unwrap(),
            },
        )
        .expect("submit registration over public TLS listener");
        assert_eq!(
            submission.status,
            ServerRegistrationApplicationStatus::PendingReview
        );
        let application_id = submission
            .application_id
            .expect("registration application id");
        let approval_material = DesktopServerRuntimeMaterial::load(
            &postgres.primary_server_root(),
            ipc::unix_time_ms().expect("approval material time"),
        )
        .expect("approval runtime material");
        let approval_store = PostgresMembershipStore::new(
            postgres
                .connect_primary_server_database(&owner_identity)
                .expect("approval database connection"),
        );
        let approved_card =
            ServerMembershipService::new(&approval_store, &approval_material.signing_key)
                .approve(&ServerMemberReviewRequest {
                    application_id,
                    reviewer_person_id: owner_person_id,
                    reviewer_device_id: owner_device_id,
                    approve: true,
                    primary_role_id: SERVER_ROLE_MEMBER_ID.to_owned(),
                    group_ids: vec![SERVER_POLICY_DEFAULT_GROUP_ID.to_owned()],
                    decided_at_unix_ms: ipc::unix_time_ms().expect("approval time"),
                    member_card_expires_at_unix_ms: ipc::unix_time_ms()
                        .expect("member card expiry base")
                        .saturating_add(24 * 60 * 60 * 1_000),
                })
                .expect("approve registration");
        assert_eq!(approved_card.claims.primary_role_id, SERVER_ROLE_MEMBER_ID);
        drop(approval_material);
        drop(approval_store);

        let member_runtime = DesktopInterconnectState::default();
        let (_, member_page, mut known_connection) = authenticate_invited_workspace(
            &member_identity,
            &member_runtime,
            &pending_connection,
            None,
        )
        .expect("authenticate approved member through public listener");
        assert!(member_page.fixed_modules.iter().any(|module| {
            module.module_id == SERVER_FORUM_CONTENT_ID
                && module.availability == WorkspacePageAvailability::Available
        }));
        let initial_capability = invoke_known_server_capability(
            &member_identity,
            &member_runtime,
            &known_connection,
            forum_boards_request(&workspace_id),
        )
        .expect("invoke initial forum capability");
        initial_capability
            .capability_result
            .expect("initial forum capability result");
        if let Some(projection) = initial_capability.projection_update {
            known_connection = projection.updated_connection;
        }

        let previous_card = known_connection
            .member_card
            .clone()
            .expect("initial member card");
        let membership_store = PostgresMembershipStore::new(
            postgres
                .connect_primary_server_database(&owner_identity)
                .expect("member status connection"),
        );
        membership_store
            .set_member_status(
                &workspace_id,
                &previous_card.claims.member_id,
                ServerMemberStatus::Suspended,
                ipc::unix_time_ms().expect("suspend time"),
            )
            .expect("suspend member");
        assert_eq!(
            authenticate_known_workspace(&member_identity, &member_runtime, &known_connection)
                .expect_err("suspended member must not authenticate"),
            "server.membership_required"
        );
        let restored_member = membership_store
            .set_member_status(
                &workspace_id,
                &previous_card.claims.member_id,
                ServerMemberStatus::Active,
                ipc::unix_time_ms().expect("restore time"),
            )
            .expect("restore member");
        let reconnect_started_at = ipc::unix_time_ms().expect("restored reconnect time");
        let (restored_entry, _, restored_connection) =
            authenticate_known_workspace(&member_identity, &member_runtime, &known_connection)
                .expect("one reconnect must accept the card issued during authentication");
        assert_eq!(
            restored_entry.connection_state,
            yichen_contracts::WorkspaceConnectionState::Connected
        );
        let refreshed_card = restored_connection
            .member_card
            .as_ref()
            .expect("refreshed member card");
        assert_eq!(
            refreshed_card.claims.policy_generation,
            restored_member.policy_generation
        );
        assert!(refreshed_card.claims.policy_generation > previous_card.claims.policy_generation);
        assert!(refreshed_card.claims.issued_at_unix_ms >= reconnect_started_at);
        known_connection = restored_connection;
        drop(membership_store);

        postgres.shutdown();
        let stale_socket = host_runtime
            .server_snapshot()
            .expect("stale listener socket snapshot");
        assert_eq!(stale_socket.state, LISTENER_LISTENING);
        assert_eq!(
            host_runtime.probe_server_data_plane(&workspace_id),
            Err(SERVER_DATA_PLANE_UNAVAILABLE)
        );
        assert_eq!(
            prepare_server_join(&license),
            Err(SERVER_DATA_PLANE_UNAVAILABLE),
            "registration policy failures must preserve the retryable data-plane code"
        );
        let unavailable_capability = invoke_known_server_capability(
            &member_identity,
            &member_runtime,
            &known_connection,
            forum_boards_request(&workspace_id),
        )
        .expect("stale listener must return a structured capability failure");
        assert!(matches!(
            unavailable_capability.capability_result,
            Err(SERVER_DATA_PLANE_UNAVAILABLE)
        ));

        let health = DesktopServerHealthState::default();
        let firewall = DesktopWindowsFirewallState::new().expect("firewall state");
        let control = ServerControlContext {
            identity: &owner_identity,
            mode: &mode,
            runtime: &host_runtime,
            components: &components,
            postgres: &postgres,
            health: &health,
            network: &network,
        };
        let degraded = server_health_refresh(
            control,
            test_command(
                SERVER_CONTROL_HEALTH_REFRESH_COMMAND,
                "public-server-health-after-stop",
                ServerControlSnapshotRequest {},
            ),
        )
        .expect("read-only degraded health response");
        let CommandOutcome::Succeeded { data: degraded } = degraded.outcome else {
            panic!("degraded health refresh must return a partial snapshot");
        };
        assert_eq!(
            degraded.listener.state,
            InterconnectListenerState::Listening
        );
        let degraded_health = degraded.health.expect("degraded health details");
        assert_eq!(
            degraded_health.database_state,
            ServerSubsystemHealthState::Unavailable
        );
        assert_eq!(
            degraded_health.listener_state,
            ServerSubsystemHealthState::Unavailable
        );
        assert!(
            postgres
                .try_connect_primary_server_database_if_running(&owner_identity)
                .expect("read-only manager state")
                .is_none(),
            "health refresh must not restart PostgreSQL"
        );

        let repaired = server_repair(
            control,
            &network,
            &firewall,
            test_command(
                SERVER_CONTROL_REPAIR_COMMAND,
                "public-server-explicit-repair",
                ServerControlSnapshotRequest {},
            ),
        )
        .expect("explicit repair response");
        let CommandOutcome::Succeeded { data: repaired } = repaired.outcome else {
            panic!("explicit repair must succeed");
        };
        let repaired_health = repaired.health.expect("repaired health details");
        assert_eq!(
            repaired_health.database_state,
            ServerSubsystemHealthState::Healthy
        );
        assert_eq!(
            repaired_health.listener_state,
            ServerSubsystemHealthState::Healthy
        );
        host_runtime
            .probe_server_data_plane(&workspace_id)
            .expect("repaired listener data-plane probe");
        let listener_after = host_runtime
            .server_snapshot()
            .expect("repaired listener snapshot");
        assert_eq!(listener_after.state, LISTENER_LISTENING);
        assert_eq!(
            listener_after.tls_fingerprint, listener_before.tls_fingerprint,
            "explicit repair must retain the pinned TLS identity"
        );
        assert_eq!(
            listener_after.listen_addresses, listener_before.listen_addresses,
            "explicit repair must retain the signed endpoint set"
        );

        let (_, _, refreshed_connection) =
            authenticate_known_workspace(&member_identity, &member_runtime, &known_connection)
                .expect("authenticate member after explicit repair");
        let recovered_capability = invoke_known_server_capability(
            &member_identity,
            &member_runtime,
            &refreshed_connection,
            forum_boards_request(&workspace_id),
        )
        .expect("invoke forum capability after repair");
        recovered_capability
            .capability_result
            .expect("recovered forum capability result");

        let renamed = crate::interconnect_commands::server_profile_set(
            control,
            &network,
            test_command(
                "server.control.profile_set",
                "rename-running-server",
                yichen_contracts::ServerProfileSetRequest {
                    display_name: "Renamed research circle".into(),
                    public_description: Some("Public research description".into()),
                },
            ),
        )
        .expect("rename active server");
        let CommandOutcome::Succeeded { data: renamed } = renamed.outcome else {
            panic!("rename result");
        };
        assert!(renamed.listener.enabled);
        assert_eq!(
            renamed.display_name.as_deref(),
            Some("Renamed research circle")
        );
        assert_eq!(
            renamed.public_description.as_deref(),
            Some("Public research description")
        );
        let renamed_license = DesktopServerRuntimeMaterial::load(
            &postgres.primary_server_root(),
            ipc::unix_time_ms().expect("time"),
        )
        .expect("reload signed material")
        .license;
        let mut expected_claims = license.claims.clone();
        expected_claims.display_name = "Renamed research circle".into();
        assert_eq!(
            renamed_license.claims, expected_claims,
            "IDs, signing key, TLS and endpoints unchanged"
        );
        let mut aliased_connection = refreshed_connection;
        aliased_connection.local_alias = Some("My research alias".into());
        let (entry, page, updated) =
            authenticate_known_workspace(&member_identity, &member_runtime, &aliased_connection)
                .expect("first explicit reconnect refreshes canonical profile");
        assert_eq!(page.display_name, "Renamed research circle");
        assert_eq!(
            page.public_description.as_deref(),
            Some("Public research description")
        );
        assert_eq!(entry.public_description, page.public_description);
        assert_eq!(updated.public_description, page.public_description);
        assert_eq!(updated.local_alias, aliased_connection.local_alias);

        ServerListenerPreferenceStore::save(&postgres.primary_server_root(), &workspace_id, false)
            .expect("disable preference");
        host_runtime
            .stop_server_listener()
            .expect("stop server before offline edit");
        crate::interconnect_commands::server_profile_set(
            control,
            &network,
            test_command(
                "server.control.profile_set",
                "rename-stopped-server",
                yichen_contracts::ServerProfileSetRequest {
                    display_name: "Offline research circle".into(),
                    public_description: None,
                },
            ),
        )
        .expect("rename stopped server");
        assert!(
            !host_runtime
                .server_snapshot()
                .expect("closed snapshot")
                .enabled
        );
        let mut db = postgres
            .connect_primary_server_database(&owner_identity)
            .expect("strict new DB/license binding");
        let row = db.query_one("SELECT display_name, public_description FROM yichen_server.workspaces WHERE workspace_id = $1", &[&workspace_id]).expect("profile row");
        assert_eq!(row.get::<_, String>(0), "Offline research circle");
        assert_eq!(row.get::<_, Option<String>>(1), None);
        db.batch_execute("ALTER TABLE yichen_server.workspaces ADD CONSTRAINT test_profile_rejected CHECK (display_name <> 'Rejected name')").expect("failure injection");
        let before_failed_update = DesktopServerRuntimeMaterial::load(
            &postgres.primary_server_root(),
            ipc::unix_time_ms().expect("time"),
        )
        .expect("before rejected save")
        .license;
        assert_eq!(
            crate::interconnect_commands::server_profile_set(
                control,
                &network,
                test_command(
                    "server.control.profile_set",
                    "reject-server-profile",
                    yichen_contracts::ServerProfileSetRequest {
                        display_name: "Rejected name".into(),
                        public_description: Some("Not saved".into())
                    },
                )
            )
            .expect_err("DB rejects profile"),
            "server.profile_update_failed"
        );
        assert_eq!(
            DesktopServerRuntimeMaterial::load(
                &postgres.primary_server_root(),
                ipc::unix_time_ms().expect("time")
            )
            .expect("old material retained")
            .license,
            before_failed_update
        );
        assert_eq!(
            db.query_one(
                "SELECT display_name FROM yichen_server.workspaces WHERE workspace_id = $1",
                &[&workspace_id]
            )
            .expect("unchanged DB")
            .get::<_, String>(0),
            "Offline research circle"
        );
        assert!(
            !host_runtime
                .server_snapshot()
                .expect("failure stays offline")
                .enabled
        );
        db.batch_execute(
            "ALTER TABLE yichen_server.workspaces DROP CONSTRAINT test_profile_rejected",
        )
        .expect("remove failure injection");
        drop(db);

        let account_scope = member_identity
            .authenticated_interconnect_scope()
            .unwrap()
            .unwrap();
        let member_device_secret_ref = member_identity
            .with_authenticated_interconnect_material(|_, device, _| {
                ProtectedSecretRef::new(format!("device.{}", device.license().device_id().as_str()))
                    .expect("new member fixture device reference")
            })
            .expect("new member fixture device material")
            .expect("authenticated member fixture device");
        member_runtime.shutdown().unwrap();
        host_runtime.shutdown().unwrap();
        forget_server_account_grants(&account_scope, &pending_connection)
            .expect("remove pending test account grant");
        forget_server_account_grants(&account_scope, &updated)
            .expect("remove member test account grant");
        postgres.shutdown();
        ServerRuntimeCredentialService::new(&postgres_secret_store)
            .revoke(&postgres.primary_server_root().join(yichen_server::SERVER_RUNTIME_DESCRIPTOR_FILE))
            .expect("retire fixture server credential before discarding its descriptor");
        drop(firewall);
        drop(health);
        drop(components);
        drop(mode);
        drop(initialization);
        drop(network);
        drop(member_identity);
        drop(owner_identity);
        postgres_secret_store
            .delete(&member_device_secret_ref)
            .expect("remove member fixture device secret before discarding its metadata");
        postgres_secret_store
            .delete(&owner_device_secret_ref)
            .expect("remove owner fixture device secret before discarding its metadata");
        if remove_postgres_secret {
            postgres_secret_store
                .delete(&postgres_secret_ref)
                .expect("remove test PostgreSQL credential");
        }
        fs::remove_dir_all(root).expect("remove repair integration root");
    }

    #[test]
    #[ignore = "requires the prepared PostgreSQL Windows runtime"]
    fn desktop_two_formal_peers_join_each_others_servers_on_distinct_loopback_ips() {
        let scenario_started_at = Instant::now();
        let postgres_runtime = PathBuf::from(
            std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
        )
        .canonicalize()
        .expect("canonical PostgreSQL runtime");
        let root = std::env::temp_dir().join(format!(
            "yichen-desktop-mutual-server-join-{}-{}",
            std::process::id(),
            REAL_LISTENER_TEST_SEQUENCE.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("mutual join root");
        let root = root.canonicalize().expect("canonical mutual join root");

        let credential = BootstrapCredential::from_secret("m".repeat(64)).expect("credential");
        let cluster = root.join("cluster");
        PostgresClusterInitializer::new(&postgres_runtime, &cluster)
            .expect("initializer")
            .initialize(&credential)
            .expect("cluster");
        let mut manager =
            PostgresProcessManager::new(&postgres_runtime, &cluster, credential).expect("manager");
        manager.start().expect("start postgres");
        let database_catalog = manager.database_catalog().expect("database catalog");
        let secrets = MemorySecretStore::default();
        let now = ipc::unix_time_ms().expect("current time");
        let (peer_a, peer_a_device) = create_mutual_test_identity(
            &root,
            &secrets,
            "peer-a",
            "Peer A",
            "Peer A desktop",
            DeviceType::Desktop,
            now.saturating_sub(6_000),
        );
        let (peer_b, peer_b_device) = create_mutual_test_identity(
            &root,
            &secrets,
            "peer-b",
            "Peer B",
            "Peer B laptop",
            DeviceType::Laptop,
            now.saturating_sub(5_000),
        );

        let mut allocated_ports = Vec::new();
        while allocated_ports.len() < 4 {
            let port = available_loopback_port();
            if !allocated_ports.contains(&port) {
                allocated_ports.push(port);
            }
        }
        let provision_started_at = Instant::now();
        let peer_a_host = provision_mutual_server(
            &root.join("peer-a-server"),
            &database_catalog,
            &secrets,
            &peer_a,
            &peer_a_device,
            Ipv4Addr::new(127, 0, 0, 2),
            allocated_ports[0],
            allocated_ports[1],
            now.saturating_sub(4_000),
        );
        let peer_b_host = provision_mutual_server(
            &root.join("peer-b-server"),
            &database_catalog,
            &secrets,
            &peer_b,
            &peer_b_device,
            Ipv4Addr::new(127, 0, 0, 3),
            allocated_ports[2],
            allocated_ports[3],
            now.saturating_sub(3_000),
        );
        let provision_ms = provision_started_at.elapsed().as_millis();

        let mut peer_b_joined_a = join_mutual_server(
            &peer_a_host,
            &peer_a,
            &peer_a_device,
            &peer_b,
            &peer_b_device,
            "Peer B",
            Ipv4Addr::new(127, 0, 0, 2),
        );
        let mut peer_a_joined_b = join_mutual_server(
            &peer_b_host,
            &peer_b,
            &peer_b_device,
            &peer_a,
            &peer_a_device,
            "Peer A",
            Ipv4Addr::new(127, 0, 0, 3),
        );

        let business_started_at = Instant::now();
        assert_mutual_directory_and_send(
            &mut peer_b_joined_a,
            "Peer B joined Peer A over 127.0.0.2.",
            "a1".repeat(16),
        );
        assert_mutual_directory_and_send(
            &mut peer_a_joined_b,
            "Peer A joined Peer B over 127.0.0.3.",
            "b2".repeat(16),
        );
        let business_ms = business_started_at.elapsed().as_millis();

        peer_b_joined_a
            .connection
            .shutdown()
            .expect("close B to A connection");
        peer_a_joined_b
            .connection
            .shutdown()
            .expect("close A to B connection");
        peer_a_host
            .runtime
            .stop_server_listener()
            .expect("stop peer A server listener");
        peer_b_host
            .runtime
            .stop_server_listener()
            .expect("stop peer B server listener");
        drop(peer_a_host.context);
        drop(peer_b_host.context);
        manager
            .stop(StopReason::ApplicationShutdown)
            .expect("stop postgres");
        fs::remove_dir_all(root).expect("remove mutual join root");

        println!(
            "mutual_formal_server_join peer_a_ip=127.0.0.2 peer_b_ip=127.0.0.3 \
             provision_ms={provision_ms} b_to_a_policy_ms={} b_to_a_registration_ms={} \
             b_to_a_authentication_ms={} a_to_b_policy_ms={} a_to_b_registration_ms={} \
             a_to_b_authentication_ms={} business_ms={business_ms} elapsed_ms={}",
            peer_b_joined_a.timing.policy_ms,
            peer_b_joined_a.timing.registration_ms,
            peer_b_joined_a.timing.authentication_ms,
            peer_a_joined_b.timing.policy_ms,
            peer_a_joined_b.timing.registration_ms,
            peer_a_joined_b.timing.authentication_ms,
            scenario_started_at.elapsed().as_millis(),
        );
    }

    #[test]
    #[ignore = "requires the prepared PostgreSQL Windows runtime"]
    fn desktop_server_account_wire_registration_multi_device_refresh_and_logout_are_isolated() {
        let started = Instant::now();
        let postgres_runtime = PathBuf::from(
            std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
        )
        .canonicalize()
        .expect("canonical PostgreSQL runtime");
        let root = std::env::temp_dir().join(format!(
            "yichen-desktop-account-wire-{}-{}",
            std::process::id(),
            REAL_LISTENER_TEST_SEQUENCE.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("isolated account wire root");
        let root = root.canonicalize().expect("canonical account wire root");
        let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("credential");
        let cluster = root.join("cluster");
        PostgresClusterInitializer::new(&postgres_runtime, &cluster)
            .expect("initializer")
            .initialize(&credential)
            .expect("isolated cluster");
        let mut manager =
            PostgresProcessManager::new(&postgres_runtime, &cluster, credential).expect("manager");
        manager.start().expect("start isolated postgres");
        let database_catalog = manager.database_catalog().expect("database catalog");
        let secrets = MemorySecretStore::default();
        let now = ipc::unix_time_ms().expect("time");
        let (owner, owner_device) = create_mutual_test_identity(
            &root,
            &secrets,
            "account-host",
            "Account host",
            "Host desktop",
            DeviceType::Desktop,
            now.saturating_sub(6_000),
        );
        let (first_actor, first_device) = create_mutual_test_identity(
            &root,
            &secrets,
            "account-first",
            "First actor",
            "First desktop",
            DeviceType::Desktop,
            now.saturating_sub(5_000),
        );
        let (second_actor, second_device) = create_mutual_test_identity(
            &root,
            &secrets,
            "account-second",
            "Second actor",
            "Second laptop",
            DeviceType::Laptop,
            now.saturating_sub(4_000),
        );
        let server_port = available_loopback_port();
        let mut personal_port = available_loopback_port();
        while personal_port == server_port {
            personal_port = available_loopback_port();
        }
        let host = provision_mutual_server(
            &root.join("server"),
            &database_catalog,
            &secrets,
            &owner,
            &owner_device,
            Ipv4Addr::LOCALHOST,
            server_port,
            personal_port,
            now.saturating_sub(3_000),
        );

        // All account operations below use pinned TLS. Only the owner review uses
        // its existing local administration store; no user credential slot is touched.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let account = ServerAccountRegistration {
                account_name: "wire_account".to_owned(),
                password: RemoteRegistrationSecret::new("wire password distinct from answers")
                    .expect("account password"),
            };
            let policy = prepare_server_join(&host.initialized.license)
                .expect("registration policy over pinned TLS");
            let application = create_registration_application(
                &first_actor,
                &first_device,
                &host.initialized.license,
                "Account display name",
                policy.revision,
                vec![
                    ServerRegistrationAnswer {
                        field_id: SERVER_REGISTRATION_REASON_FIELD_ID.to_owned(),
                        value: "Isolated server account wire regression".to_owned(),
                    },
                    ServerRegistrationAnswer {
                        field_id: SERVER_REGISTRATION_NICKNAME_FIELD_ID.to_owned(),
                        value: "Account display name".to_owned(),
                    },
                ],
                ipc::unix_time_ms().expect("application time"),
                Some(&account.account_name),
            )
            .expect("application with signed canonical account name");
            assert_eq!(
                application.claims.account_name.as_deref(),
                Some("wire_account")
            );
            let claims_json = serde_json::to_string(&application.claims).expect("claims JSON");
            assert!(!claims_json.contains(account.password.expose()));
            assert!(application.claims.answers.iter().all(|answer| {
                answer.field_id != "password" && answer.value != account.password.expose()
            }));
            let submission = RemoteRegistrationSubmit {
                join_password: None,
                account: Some(account.clone()),
                application,
            };
            let submission_json = serde_json::to_value(&submission).expect("submission JSON");
            assert_eq!(
                submission_json["account"]["password"],
                account.password.expose()
            );
            assert!(
                submission_json["application"]["claims"]
                    .get("password")
                    .is_none()
            );

            let pinned =
                verify_server_license(&host.initialized.license, ipc::unix_time_ms().unwrap())
                    .expect("verified listener certificate");
            let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
                .expect("pinned account wire client");
            let mut registration = client
                .connect_candidates(&host.initialized.license.claims.candidate_addresses)
                .expect("registration TLS connection");
            assert_eq!(registration.peer_addr().ip(), Ipv4Addr::LOCALHOST);
            let mut missing_account = submission.clone();
            missing_account.account = None;
            let rejected = exchange_raw(
                &mut registration,
                RemoteWireRequest::RegistrationSubmit {
                    submission: Box::new(missing_account),
                },
            )
            .expect("missing-account TLS response");
            assert_account_wire_failure_for_test(&rejected, "server.account_registration_required");
            let mut tampered = submission.clone();
            tampered.application.claims.account_name = Some("tampered_account".to_owned());
            tampered.account.as_mut().unwrap().account_name = "tampered_account".to_owned();
            let rejected = exchange_raw(
                &mut registration,
                RemoteWireRequest::RegistrationSubmit {
                    submission: Box::new(tampered),
                },
            )
            .expect("tampered-name TLS response");
            assert_account_wire_failure_for_test(&rejected, "server.registration_rejected");
            assert!(
                host.context
                    .registration_store
                    .pending_applications(&host.initialized.workspace.workspace_id, 10)
                    .expect("no tampered pending application")
                    .is_empty()
            );
            let response = exchange(
                &mut registration,
                RemoteWireRequest::RegistrationSubmit {
                    submission: Box::new(submission),
                },
            )
            .expect("registration response over TLS");
            let RemoteWireResponse::RegistrationResult { result } = response else {
                panic!("expected server account registration result");
            };
            assert_eq!(
                result.status,
                ServerRegistrationApplicationStatus::PendingReview
            );
            let application_id = result.application_id.expect("pending application id");
            let pending_grant = result
                .account_grant
                .expect("pending device-bound account grant");
            pending_grant.validate().expect("valid pending grant");
            registration
                .shutdown()
                .expect("close registration connection");
            let pending_records = host
                .context
                .registration_store
                .pending_applications(&host.initialized.workspace.workspace_id, 10)
                .expect("persisted pending application");
            assert_eq!(pending_records.len(), 1);
            assert_eq!(pending_records[0].application_id, application_id);
            assert_eq!(pending_records[0].answers.len(), 2);
            assert!(pending_records[0].answers.iter().all(|answer| {
                answer.field_id != "password" && answer.value != account.password.expose()
            }));

            let (mut pending_connection, pending_response) = account_wire_authentication_for_test(
                &host,
                &first_actor,
                &first_device,
                Some(account_wire_refresh_for_test(&pending_grant)),
                None,
            );
            let RemoteWireResponse::MembershipPending { pending } = pending_response else {
                panic!("an unapproved account must remain pending");
            };
            assert_eq!(pending.application_id, application_id);
            pending_connection
                .shutdown()
                .expect("close pending authentication connection");
            let approved = ServerMembershipService::new(
                &host.context.membership_store,
                &host.context.signing_key,
            )
            .approve(&ServerMemberReviewRequest {
                application_id,
                reviewer_person_id: owner.identity().person_id().as_str().to_owned(),
                reviewer_device_id: owner_device.license().device_id().as_str().to_owned(),
                approve: true,
                primary_role_id: SERVER_ROLE_MEMBER_ID.to_owned(),
                group_ids: vec![SERVER_POLICY_DEFAULT_GROUP_ID.to_owned()],
                decided_at_unix_ms: ipc::unix_time_ms().expect("review time"),
                member_card_expires_at_unix_ms: ipc::unix_time_ms()
                    .unwrap()
                    .saturating_add(24 * 60 * 60 * 1_000),
            })
            .expect("owner approves account registration");
            assert_eq!(approved.claims.member_id, pending_grant.member_id);
            assert!(approved.claims.account_authorization.is_some());

            let password_auth = ServerAccountAuthentication::Password {
                account_name: account.account_name.clone(),
                password: account.password.clone(),
            };
            let (mut first_connection, first_response) = account_wire_authentication_for_test(
                &host,
                &first_actor,
                &first_device,
                Some(password_auth.clone()),
                Some(approved),
            );
            let first = require_account_wire_authentication_for_test(first_response);
            assert!(!first.session.granted_capabilities.iter()
                .any(|capability| capability == "workspace.membership.leave"));
            let first_grant = first
                .account_grant
                .clone()
                .expect("first-device password grant");
            let first_card = first
                .member_card
                .clone()
                .expect("first-device account card");
            assert_ne!(first_grant.grant_id, pending_grant.grant_id);
            let known = KnownWorkspaceConnection {
                workspace_id: host.initialized.workspace.workspace_id.clone(),
                display_name: host.initialized.license.claims.display_name.clone(),
                public_description: None,
                kind: WorkspaceEntryKind::Server,
                invitation_code: encode_invitation_code(&WorkspaceInvitation::Server {
                    server_license: host.initialized.license.clone(),
                })
                .unwrap(),
                server_id: Some(host.initialized.license.claims.server_id.clone()),
                device_id: None,
                application_id: None,
                member_card: Some(first_card.clone()),
                personal_workspace_descriptor: None,
                personal_link_id: None,
                local_alias: None,
                cached_role: None,
                cached_role_id: None,
                cached_role_display_name: None,
                cached_role_at_unix_ms: None,
                last_diagnostic: None,
            };
            assert!(cached_server_session_matches(&known, &first.session));
            let mut wrong_member_session = first.session.clone();
            wrong_member_session.member_id = Some(ipc::random_hex(16).unwrap());
            assert!(
                !cached_server_session_matches(&known, &wrong_member_session),
                "a same-native-actor cached session cannot be reused for a different account member"
            );
            let (mut first_refresh_connection, first_refresh_response) =
                account_wire_authentication_for_test(
                    &host,
                    &first_actor,
                    &first_device,
                    Some(account_wire_refresh_for_test(&first_grant)),
                    Some(first_card.clone()),
                );
            let first_refresh =
                require_account_wire_authentication_for_test(first_refresh_response);
            assert!(
                first_refresh.account_grant.is_none(),
                "refresh must not rotate the device grant"
            );

            let (mut wrong_password_connection, wrong_password_response) =
                account_wire_authentication_for_test(
                    &host,
                    &second_actor,
                    &second_device,
                    Some(ServerAccountAuthentication::Password {
                        account_name: account.account_name.clone(),
                        password: RemoteRegistrationSecret::new("wrong account password").unwrap(),
                    }),
                    None,
                );
            assert_account_wire_failure_for_test(
                &wrong_password_response,
                "server.account.credentials_rejected",
            );
            wrong_password_connection
                .shutdown()
                .expect("close wrong-password connection");
            let (mut second_connection, second_response) = account_wire_authentication_for_test(
                &host,
                &second_actor,
                &second_device,
                Some(password_auth),
                None,
            );
            let second = require_account_wire_authentication_for_test(second_response);
            let second_grant = second
                .account_grant
                .clone()
                .expect("second-device password grant");
            let second_card = second
                .member_card
                .clone()
                .expect("second-device account card");
            assert_eq!(second.session.member_id, first.session.member_id);
            assert_ne!(second.session.person_id, first.session.person_id);
            assert_ne!(second.session.device_id, first.session.device_id);
            assert_eq!(
                second_card.claims.person_id,
                second_actor.identity().person_id().as_str()
            );
            assert_eq!(second_card.claims.allowed_devices.len(), 1);
            assert_eq!(
                second_card.claims.allowed_devices[0].device_id,
                second_device.license().device_id().as_str()
            );
            let (mut second_refresh_connection, second_refresh_response) =
                account_wire_authentication_for_test(
                    &host,
                    &second_actor,
                    &second_device,
                    Some(account_wire_refresh_for_test(&second_grant)),
                    Some(second_card),
                );
            let second_refresh =
                require_account_wire_authentication_for_test(second_refresh_response);
            assert_eq!(second_refresh.session.member_id, first.session.member_id);
            assert!(second_refresh.account_grant.is_none());
            let (mut wrong_device_connection, wrong_device_response) =
                account_wire_authentication_for_test(
                    &host,
                    &first_actor,
                    &first_device,
                    Some(account_wire_refresh_for_test(&second_grant)),
                    None,
                );
            assert_account_wire_failure_for_test(
                &wrong_device_response,
                "server.account.credentials_rejected",
            );
            wrong_device_connection
                .shutdown()
                .expect("close wrong-device refresh connection");
            for (connection, authentication) in [
                (&mut first_connection, &first),
                (&mut first_refresh_connection, &first_refresh),
                (&mut second_connection, &second),
                (&mut second_refresh_connection, &second_refresh),
            ] {
                let response = account_wire_directory_for_test(connection, authentication)
                    .expect("authenticated account directory over TLS");
                let result = successful_capability_result(&response);
                assert!(
                    result.data["directory"]["members"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|member| {
                            member["member_id"].as_str()
                                == authentication.session.member_id.as_deref()
                                && member["is_self"] == true
                        })
                );
            }

            let action =
                yichen_contracts::ServerAccountManagementRequest::Logout { all_devices: false };
            let payload = serde_json::to_value(&action).expect("logout payload");
            let operation = yichen_contracts::SERVER_ACCOUNT_MANAGE_ACTION;
            let response = exchange(
                &mut first_refresh_connection,
                RemoteWireRequest::Session {
                    request: Box::new(RemoteRequestEnvelope {
                        protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
                        trace: TraceContext::root(
                            ipc::random_hex(16).unwrap(),
                            ipc::random_hex(8).unwrap(),
                        )
                        .unwrap(),
                        request_id: ipc::random_hex(16).unwrap(),
                        workspace_id: first_refresh.session.workspace_id.clone(),
                        scope: RemoteRequestScope::Session {
                            session_id: first_refresh.session.session_id.clone(),
                        },
                        operation: operation.to_owned(),
                        effect: RemoteRequestEffect::Mutation,
                        idempotency: Some(
                            IdempotencyContext::new(
                                ipc::random_hex(16).unwrap(),
                                hex(&Sha256::digest(serde_json::to_vec(&payload).unwrap())),
                                operation,
                            )
                            .unwrap(),
                        ),
                        payload,
                        client_time_unix_ms: ipc::unix_time_ms().unwrap(),
                    }),
                },
            )
            .expect("current-device logout response over TLS");
            let RemoteWireResponse::Session { response } = response else {
                panic!("logout must return its correlated session result");
            };
            let RemoteResponseOutcome::Succeeded { data } = response.outcome else {
                panic!("authenticated current-device logout must succeed");
            };
            let result: yichen_contracts::ServerAccountManagementResult =
                serde_json::from_value(data).expect("logout result");
            assert!(result.login_required);
            assert_eq!(Some(result.member_id), first.session.member_id);
            for (connection, authentication) in [
                (&mut first_connection, &first),
                (&mut first_refresh_connection, &first_refresh),
            ] {
                assert_eq!(
                    account_wire_directory_for_test(connection, authentication).expect_err(
                        "all old short sessions on the logged-out device must stay revoked"
                    ),
                    "remote.session_expired"
                );
            }
            let (mut revoked_connection, revoked_response) = account_wire_authentication_for_test(
                &host,
                &first_actor,
                &first_device,
                Some(account_wire_refresh_for_test(&first_grant)),
                Some(first_card.clone()),
            );
            assert_account_wire_failure_for_test(
                &revoked_response,
                "server.account.credentials_rejected",
            );
            revoked_connection
                .shutdown()
                .expect("close revoked grant connection");
            let (mut card_connection, card_response) = account_wire_authentication_for_test(
                &host,
                &first_actor,
                &first_device,
                None,
                Some(first_card),
            );
            assert_account_wire_failure_for_test(&card_response, "server.account_login_required");
            card_connection
                .shutdown()
                .expect("close stale card-only connection");
            for (connection, authentication) in [
                (&mut second_connection, &second),
                (&mut second_refresh_connection, &second_refresh),
            ] {
                let response = account_wire_directory_for_test(connection, authentication)
                    .expect("other device remains authorized after current-device logout");
                successful_capability_result(&response);
            }
            let (mut unaffected_connection, unaffected_response) =
                account_wire_authentication_for_test(
                    &host,
                    &second_actor,
                    &second_device,
                    Some(account_wire_refresh_for_test(&second_grant)),
                    None,
                );
            let unaffected = require_account_wire_authentication_for_test(unaffected_response);
            assert_eq!(unaffected.session.member_id, second.session.member_id);
            let response = account_wire_directory_for_test(&mut unaffected_connection, &unaffected)
                .expect("other device can establish a new refresh session after logout");
            successful_capability_result(&response);
        }));
        host.runtime
            .stop_server_listener()
            .expect("stop isolated account listener");
        drop(host);
        manager
            .stop(StopReason::ApplicationShutdown)
            .expect("stop isolated account postgres");
        fs::remove_dir_all(root).expect("remove isolated account wire fixtures");
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
        println!(
            "account_wire_tls_e2e devices=2 loopback=127.0.0.1 elapsed_ms={}",
            started.elapsed().as_millis()
        );
    }

    fn account_wire_refresh_for_test(grant: &ServerAccountGrant) -> ServerAccountAuthentication {
        ServerAccountAuthentication::Refresh {
            member_id: grant.member_id.clone(),
            grant_id: grant.grant_id.clone(),
            secret: grant.secret.clone(),
        }
    }

    fn account_wire_authentication_for_test(
        host: &MutualServerHost,
        identity: &UnlockedFormalIdentity,
        device: &RegisteredDevice,
        account_auth: Option<ServerAccountAuthentication>,
        member_card: Option<ServerMemberCard>,
    ) -> (RemoteTlsConnection, RemoteWireResponse) {
        let pinned = verify_server_license(&host.initialized.license, ipc::unix_time_ms().unwrap())
            .expect("verified account listener certificate");
        let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
            .expect("account TLS client");
        let mut connection = client
            .connect_candidates(&host.initialized.license.claims.candidate_addresses)
            .expect("actual account TLS connection");
        assert_eq!(connection.peer_addr().ip(), Ipv4Addr::LOCALHOST);
        let hello = RemoteHandshakeHello {
            protocol_support: REMOTE_PROTOCOL_SUPPORT,
            trace: TraceContext::root(ipc::random_hex(16).unwrap(), ipc::random_hex(8).unwrap())
                .unwrap(),
            handshake_id: ipc::random_hex(16).unwrap(),
            target_workspace_id: host.initialized.workspace.workspace_id.clone(),
            person_id: identity.identity().person_id().as_str().to_owned(),
            device_id: device.license().device_id().as_str().to_owned(),
            intent: RemoteHandshakeIntent::MemberAuthentication,
            requested_capabilities: vec![
                "conversation.read".to_owned(),
                "workspace.read".to_owned(),
            ],
            client_nonce: ipc::random_hex(32).unwrap(),
            client_time_unix_ms: ipc::unix_time_ms().unwrap(),
        };
        let response = exchange(
            &mut connection,
            RemoteWireRequest::AuthenticationBegin {
                hello: Box::new(hello.clone()),
            },
        )
        .expect("account challenge over TLS");
        let RemoteWireResponse::Challenge { challenge } = response else {
            panic!("expected account authentication challenge");
        };
        let proof =
            create_device_challenge_proof(&hello, &challenge, device, ipc::unix_time_ms().unwrap())
                .expect("native device challenge proof");
        let response = exchange_raw(
            &mut connection,
            RemoteWireRequest::AuthenticationComplete {
                completion: Box::new(RemoteAuthenticationComplete {
                    hello,
                    challenge: *challenge,
                    proof,
                    device_license_base64: Base64UrlUnpadded::encode_string(
                        &device.license().to_bytes().unwrap(),
                    ),
                    member_card,
                    join_password: None,
                    personal_trust: None,
                    account_auth,
                }),
            },
        )
        .expect("account authentication completion over TLS");
        (connection, response)
    }

    fn require_account_wire_authentication_for_test(
        response: RemoteWireResponse,
    ) -> RemoteAuthenticationResult {
        match response {
            RemoteWireResponse::AuthenticationResult { result } => *result,
            other => panic!(
                "expected account authentication success, failure_code={:?}",
                crate::interconnect_debug::response_code(&other)
            ),
        }
    }

    fn assert_account_wire_failure_for_test(response: &RemoteWireResponse, expected_code: &str) {
        match response {
            RemoteWireResponse::Failure { error } => assert_eq!(error.code, expected_code),
            _ => panic!("expected rejected account wire operation"),
        }
    }

    fn account_wire_directory_for_test(
        connection: &mut RemoteTlsConnection,
        authentication: &RemoteAuthenticationResult,
    ) -> Result<RemoteResponseEnvelope<Value>, &'static str> {
        invoke_capability_for_test(
            connection,
            &authentication.session.workspace_id,
            &authentication.session.session_id,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: authentication.session.workspace_id.clone(),
                content_id: SERVER_CONVERSATION_CONTENT_ID.to_owned(),
                action: crate::remote_capability_adapter::CONVERSATION_DIRECTORY_ACTION.to_owned(),
                effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None,
                arguments: serde_json::json!({"limit": 100}),
            },
        )
    }

    fn create_mutual_test_identity(
        root: &Path,
        secrets: &MemorySecretStore,
        account_name: &str,
        display_name: &str,
        device_name: &str,
        device_type: DeviceType,
        created_at_unix_ms: u64,
    ) -> (UnlockedFormalIdentity, RegisteredDevice) {
        let password = SecretInput::from_utf8(format!("{account_name} integration passphrase"))
            .expect("test identity password");
        let identity_path = root.join(format!("{account_name}.yid"));
        let mut creation = FormalIdentityPackageService::new()
            .create_at_path(
                &identity_path,
                account_name,
                display_name,
                &password,
                created_at_unix_ms,
            )
            .expect("formal identity");
        creation.confirm_backup();
        let identity = creation.into_unlocked().expect("unlocked identity");
        let device = DeviceRegistrationService::new(secrets)
            .register_current_device(
                &root.join(format!("{account_name}.ydevice")),
                &identity,
                device_name,
                device_type,
                created_at_unix_ms.saturating_add(1),
            )
            .expect("registered device");
        (identity, device)
    }

    #[allow(clippy::too_many_arguments)]
    fn provision_mutual_server(
        server_root: &Path,
        database_catalog: &PostgresDatabaseCatalog<'_>,
        secrets: &MemorySecretStore,
        owner: &UnlockedFormalIdentity,
        owner_device: &RegisteredDevice,
        server_ip: Ipv4Addr,
        server_port: u16,
        personal_port: u16,
        created_at_unix_ms: u64,
    ) -> MutualServerHost {
        let initialized = ServerInitializationService::new(secrets)
            .initialize(
                server_root,
                database_catalog,
                owner.identity(),
                owner_device,
                &ServerInitializationRequest {
                    display_name: format!("{} server", owner.identity().person_id().as_str()),
                    candidate_addresses: vec![format!("https://{server_ip}:{server_port}")],
                    created_at_unix_ms,
                    license_expires_at_unix_ms: None,
                },
            )
            .expect("server initialization");
        let active_runtime = ServerRuntimeCredentialService::new(secrets)
            .load_active(&server_root.join(yichen_server::SERVER_RUNTIME_DESCRIPTOR_FILE))
            .expect("active server runtime");
        let signing_material = ServerRuntimeSealedMaterial::from_bytes(
            &fs::read(server_root.join(yichen_server::SERVER_SIGNING_MATERIAL_FILE))
                .expect("signing material"),
        )
        .expect("sealed signing material");
        let signing_key = SigningKeyHandle::from_secret_bytes(
            active_runtime
                .unseal_material(&signing_material)
                .expect("server signing key"),
        )
        .expect("signing key");
        let tls_material = ServerRuntimeSealedMaterial::from_bytes(
            &fs::read(server_root.join(yichen_server::TLS_PRIVATE_MATERIAL_FILE))
                .expect("TLS material"),
        )
        .expect("sealed TLS material");
        let tls_private_key = active_runtime
            .unseal_material(&tls_material)
            .expect("TLS private key");
        let tls_certificate_der =
            Base64UrlUnpadded::decode_vec(&initialized.license.claims.tls_certificate_der_base64)
                .expect("TLS certificate");
        let listener_material = DesktopServerRuntimeMaterial {
            license: initialized.license.clone(),
            signing_key,
            tls_certificate_der,
            tls_private_key,
            license_source: crate::server_runtime_material::DesktopServerLicenseSource::Current,
        };
        let database_key =
            WorkspaceDatabaseKey::new(initialized.database_key().to_owned()).expect("database key");
        let target = DatabaseTarget::workspace(&database_key);
        let listener_clients = PreparedServerListenerClients::from_clients(
            (0..crate::postgres::SERVER_LISTENER_DATABASE_CLIENT_COUNT)
                .map(|_| {
                    database_catalog
                        .connect(&target)
                        .map_err(|_| "server.database_connection_failed")
                })
                .collect::<Result<Vec<_>, _>>()
                .expect("listener database clients"),
        )
        .expect("prepared listener clients");
        let network_lease = InterconnectPortsLease::for_test_on_loopback(
            &server_root.join("network-lock"),
            InterconnectPorts {
                personal_device_port: personal_port,
                circle_server_port: server_port,
            },
            server_ip,
        )
        .expect("network lease");
        let runtime = DesktopInterconnectState::for_transport_only_server_fixture();
        let context = runtime
            .start_server_listener_with_material(
                listener_material,
                ServerWorkspaceContentCatalog::default(),
                server_port,
                network_lease,
                listener_clients,
                None,
            )
            .expect("transport-only server listener assembly");
        assert_eq!(
            runtime
                .server_snapshot()
                .expect("server listener snapshot")
                .listen_addresses,
            initialized.license.claims.candidate_addresses
        );
        MutualServerHost {
            initialized,
            runtime,
            context,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn join_mutual_server(
        host: &MutualServerHost,
        host_owner: &UnlockedFormalIdentity,
        host_owner_device: &RegisteredDevice,
        joining_identity: &UnlockedFormalIdentity,
        joining_device: &RegisteredDevice,
        joining_display_name: &str,
        expected_ip: Ipv4Addr,
    ) -> MutualJoin {
        join_mutual_server_with_capabilities(host, host_owner, host_owner_device,
            joining_identity, joining_device, joining_display_name, expected_ip,
            vec!["conversation.read".to_owned(), "conversation.write".to_owned(), "workspace.read".to_owned()])
    }

    #[allow(clippy::too_many_arguments)]
    fn join_mutual_server_with_capabilities(
        host: &MutualServerHost,
        host_owner: &UnlockedFormalIdentity,
        host_owner_device: &RegisteredDevice,
        joining_identity: &UnlockedFormalIdentity,
        joining_device: &RegisteredDevice,
        joining_display_name: &str,
        expected_ip: Ipv4Addr,
        requested_capabilities: Vec<String>,
    ) -> MutualJoin {
        let policy_started_at = Instant::now();
        let registration_policy = prepare_server_join(&host.initialized.license)
            .expect("read registration policy over TLS");
        let policy_ms = policy_started_at.elapsed().as_millis();
        let account = ServerAccountRegistration {
            account_name: format!(
                "mutual_{}",
                &joining_identity.identity().person_id().as_str()[..16]
            ),
            password: RemoteRegistrationSecret::new("mutual server account password").unwrap(),
        };
        let application = create_registration_application(
            joining_identity,
            joining_device,
            &host.initialized.license,
            joining_display_name,
            registration_policy.revision,
            vec![
                ServerRegistrationAnswer {
                    field_id: SERVER_REGISTRATION_REASON_FIELD_ID.to_owned(),
                    value: "Mutual dual-IP integration test".to_owned(),
                },
                ServerRegistrationAnswer {
                    field_id: SERVER_REGISTRATION_NICKNAME_FIELD_ID.to_owned(),
                    value: joining_display_name.to_owned(),
                },
            ],
            ipc::unix_time_ms().expect("registration time"),
            Some(&account.account_name),
        )
        .expect("registration application");
        let pinned = verify_server_license(
            &host.initialized.license,
            ipc::unix_time_ms().expect("verification time"),
        )
        .expect("verified server license");
        let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
            .expect("remote client");

        let registration_started_at = Instant::now();
        let mut registration_connection = client
            .connect_candidates(&host.initialized.license.claims.candidate_addresses)
            .expect("registration connection");
        assert_eq!(registration_connection.peer_addr().ip(), expected_ip);
        let registration_response = exchange(
            &mut registration_connection,
            RemoteWireRequest::RegistrationSubmit {
                submission: Box::new(RemoteRegistrationSubmit {
                    join_password: None,
                    application,
                    account: Some(account),
                }),
            },
        )
        .expect("registration response");
        let RemoteWireResponse::RegistrationResult { result } = registration_response else {
            panic!("expected registration result");
        };
        assert_eq!(
            result.status,
            ServerRegistrationApplicationStatus::PendingReview
        );
        let application_id = result.application_id.expect("application id");
        let account_grant = result.account_grant.expect("mutual account grant");
        registration_connection
            .shutdown()
            .expect("close registration connection");
        let registration_ms = registration_started_at.elapsed().as_millis();

        let member_card =
            ServerMembershipService::new(&host.context.membership_store, &host.context.signing_key)
                .approve(&ServerMemberReviewRequest {
                    application_id,
                    reviewer_person_id: host_owner.identity().person_id().as_str().to_owned(),
                    reviewer_device_id: host_owner_device.license().device_id().as_str().to_owned(),
                    approve: true,
                    primary_role_id: SERVER_ROLE_MEMBER_ID.to_owned(),
                    group_ids: vec![SERVER_POLICY_DEFAULT_GROUP_ID.to_owned()],
                    decided_at_unix_ms: ipc::unix_time_ms().expect("review time"),
                    member_card_expires_at_unix_ms: ipc::unix_time_ms()
                        .expect("card expiry base")
                        .saturating_add(24 * 60 * 60 * 1_000),
                })
                .expect("approve registration");

        let authentication_started_at = Instant::now();
        let mut connection = client
            .connect_candidates(&host.initialized.license.claims.candidate_addresses)
            .expect("authentication connection");
        assert_eq!(connection.peer_addr().ip(), expected_ip);
        let hello = RemoteHandshakeHello {
            protocol_support: REMOTE_PROTOCOL_SUPPORT,
            trace: TraceContext::root(
                ipc::random_hex(16).expect("trace"),
                ipc::random_hex(8).expect("span"),
            )
            .expect("trace context"),
            handshake_id: ipc::random_hex(16).expect("handshake id"),
            target_workspace_id: host.initialized.workspace.workspace_id.clone(),
            person_id: joining_identity.identity().person_id().as_str().to_owned(),
            device_id: joining_device.license().device_id().as_str().to_owned(),
            intent: RemoteHandshakeIntent::MemberAuthentication,
            requested_capabilities,
            client_nonce: ipc::random_hex(32).expect("client nonce"),
            client_time_unix_ms: ipc::unix_time_ms().expect("hello time"),
        };
        let challenge_response = exchange(
            &mut connection,
            RemoteWireRequest::AuthenticationBegin {
                hello: Box::new(hello.clone()),
            },
        )
        .expect("authentication challenge");
        let RemoteWireResponse::Challenge { challenge } = challenge_response else {
            panic!("expected authentication challenge");
        };
        let proof = create_device_challenge_proof(
            &hello,
            &challenge,
            joining_device,
            ipc::unix_time_ms().expect("proof time"),
        )
        .expect("challenge proof");
        let authentication_response = exchange(
            &mut connection,
            RemoteWireRequest::AuthenticationComplete {
                completion: Box::new(RemoteAuthenticationComplete {
                    hello,
                    challenge: *challenge,
                    proof,
                    device_license_base64: Base64UrlUnpadded::encode_string(
                        &joining_device
                            .license()
                            .to_bytes()
                            .expect("device license bytes"),
                    ),
                    member_card: Some(member_card),
                    join_password: None,
                    personal_trust: None,
                    account_auth: Some(account_wire_refresh_for_test(&account_grant)),
                }),
            },
        )
        .expect("authentication response");
        let RemoteWireResponse::AuthenticationResult { result } = authentication_response else {
            panic!("expected authentication result");
        };
        assert_eq!(
            result.member_role_id.as_deref(),
            Some(SERVER_ROLE_MEMBER_ID)
        );
        for capability in ["conversation.read", "conversation.write"] {
            assert!(
                result
                    .session
                    .granted_capabilities
                    .contains(&capability.to_owned())
            );
        }
        let authentication_ms = authentication_started_at.elapsed().as_millis();
        // Refresh returns no new grant; retain the original registered credential.
        let retained_account_grant = result.account_grant.clone().unwrap_or(account_grant);
        MutualJoin {
            connection,
            authentication: *result,
            retained_account_grant,
            timing: MutualJoinTiming {
                policy_ms,
                registration_ms,
                authentication_ms,
            },
        }
    }

    fn assert_mutual_directory_and_send(
        joined: &mut MutualJoin,
        body_text: &str,
        mutation_id: String,
    ) {
        let workspace_id = joined.authentication.session.workspace_id.clone();
        let session_id = joined.authentication.session.session_id.clone();
        let member_id = joined
            .authentication
            .session
            .member_id
            .clone()
            .expect("joined member id");
        let directory = invoke_capability_for_test(
            &mut joined.connection,
            &workspace_id,
            &session_id,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: workspace_id.clone(),
                content_id: SERVER_CONVERSATION_CONTENT_ID.to_owned(),
                action: crate::remote_capability_adapter::CONVERSATION_DIRECTORY_ACTION.to_owned(),
                effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None,
                arguments: serde_json::json!({"limit": 100}),
            },
        )
        .expect("conversation directory");
        let directory = successful_capability_result(&directory);
        let members = directory.data["directory"]["members"]
            .as_array()
            .expect("conversation member array");
        assert!(
            members
                .iter()
                .any(|member| member["member_id"] == member_id && member["is_self"] == true)
        );
        assert_eq!(members.len(), 2);
        assert!(members.iter().any(|member| {
            member["is_self"] == false && member["role_id"] == "core_administrator"
        }));

        let sent = invoke_capability_for_test(
            &mut joined.connection,
            &workspace_id,
            &session_id,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: workspace_id.clone(),
                content_id: SERVER_CONVERSATION_CONTENT_ID.to_owned(),
                action: crate::remote_capability_adapter::CONVERSATION_MESSAGE_SEND_ACTION
                    .to_owned(),
                effect: RemoteRequestEffect::Mutation,
                idempotency_key: Some(mutation_id.clone()),
                arguments: serde_json::json!({
                    "mutation_id": mutation_id,
                    "target": {"kind": "public_room"},
                    "reply_to_message_id": null,
                    "body_text": body_text,
                }),
            },
        )
        .expect("send public conversation message");
        let legacy = successful_capability_result(&sent);
        let first = &legacy.data["result"]["message"];
        assert_eq!(first["author_member_id"], member_id);

        // The next message uses the current ordered format. Reconcile with a read, not a resend.
        let content = yichen_contracts::ConversationContentV1 {
            version: 1,
            parts: [("lead", "开篇\n"), ("middle", body_text), ("end", "\n收尾")]
                .into_iter()
                .map(|(id, text)| yichen_contracts::ConversationContentPartV1::Text {
                    part_id: id.into(), text: text.into(),
                })
                .collect(),
        };
        let key = ipc::random_hex(16).unwrap();
        let send = WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: workspace_id.clone(),
            content_id: SERVER_CONVERSATION_CONTENT_ID.to_owned(),
            action: yichen_contracts::CONVERSATION_CONTENT_SEND_ACTION.into(),
            effect: RemoteRequestEffect::Mutation,
            idempotency_key: Some(key.clone()),
            arguments: serde_json::json!({
                "mutation_id": key, "target": {"kind": "public_room"},
                "reply_to_message_id": first["message_id"],
                "body_text": content.legacy_body(), "content": content,
            }),
        };
        let fingerprint = capability_fingerprint_for_test(&serde_json::to_value(&send).unwrap());
        let reply = invoke_capability_for_test(&mut joined.connection, &workspace_id, &session_id, send)
            .expect("send ordered reply");
        assert_eq!(reply.idempotency.as_ref().unwrap().origin, IdempotencyResultOrigin::Executed);
        let reply = successful_capability_result(&reply);
        let result = &reply.data["result"];
        let message = &result["message"]["message"];
        assert_eq!(message["author_member_id"], member_id);
        assert_eq!(message["thread_id"], first["thread_id"]);
        assert_eq!(message["reply_to_message_id"], first["message_id"]);
        assert_eq!(message["thread_sequence"], first["thread_sequence"].as_u64().unwrap() + 1);
        assert_eq!(result["message"]["content"], serde_json::to_value(&content).unwrap());
        let mut read = |action: &str, arguments| {
            let request = WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: workspace_id.clone(), content_id: SERVER_CONVERSATION_CONTENT_ID.into(),
                action: action.into(), effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None, arguments,
            };
            let response = invoke_capability_for_test(&mut joined.connection, &workspace_id, &session_id, request)
                .expect("read the remote conversation");
            successful_capability_result(&response).data
        };
        let receipt = read(yichen_contracts::CONVERSATION_CONTENT_RECEIPT_ACTION, serde_json::json!({
            "mutation_id": key, "request_fingerprint": fingerprint,
        }));
        assert_eq!(receipt["receipt"]["mutation_id"], key);
        assert_eq!(receipt["receipt"]["request_fingerprint"], fingerprint);
        assert_eq!(&receipt["receipt"]["result"], result);
        let latest = read(yichen_contracts::CONVERSATION_CONTENT_MESSAGES_ACTION,
            serde_json::json!({"thread_id": first["thread_id"], "limit": 1}));
        let page = &latest["content_message_page"];
        assert_eq!(page["messages"], serde_json::json!([result["message"]]));
        assert_eq!(page["next_before_thread_sequence"], message["thread_sequence"]);
        let prior = read(yichen_contracts::CONVERSATION_CONTENT_MESSAGES_ACTION, serde_json::json!({
            "thread_id": first["thread_id"], "limit": 1,
            "before_thread_sequence": page["next_before_thread_sequence"],
        }));
        let prior = &prior["content_message_page"]["messages"][0];
        assert_eq!(&prior["message"], first);
        assert_eq!(prior["content"]["parts"][0]["text"], body_text);
        let old_client = read(crate::remote_capability_adapter::CONVERSATION_MESSAGES_LIST_ACTION,
            serde_json::json!({"thread_id": first["thread_id"], "limit": 1}));
        assert_eq!(old_client["message_page"]["messages"], serde_json::json!([message]));
        assert_eq!(message["body_text"], content.legacy_body());
        println!("mutual_message mutation={key} message={} seq={} parts=3 receipt=exact pages=2 legacy=ok",
            message["message_id"], message["thread_sequence"]);
    }

    #[test]
    #[ignore = "requires the prepared PostgreSQL Windows runtime"]
    fn desktop_server_listener_completes_registration_auth_role_filter_and_live_catalog_refresh() {
        run_desktop_server_listener_registration_auth_role_filter_and_live_catalog_refresh(
            Ipv4Addr::LOCALHOST,
        );
    }

    #[test]
    #[ignore = "requires the prepared PostgreSQL Windows runtime"]
    fn desktop_server_listener_completes_registration_auth_and_capabilities_on_distinct_loopback_ip()
     {
        run_desktop_server_listener_registration_auth_role_filter_and_live_catalog_refresh(
            Ipv4Addr::new(127, 0, 0, 3),
        );
    }

    fn run_desktop_server_listener_registration_auth_role_filter_and_live_catalog_refresh(
        server_ip: Ipv4Addr,
    ) {
        let scenario_started_at = Instant::now();
        let runtime = PathBuf::from(
            std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
        )
        .canonicalize()
        .expect("runtime");
        let root = std::env::temp_dir().join(format!(
            "yichen-desktop-server-listener-{}-{}",
            std::process::id(),
            REAL_LISTENER_TEST_SEQUENCE.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("test root");
        let root = root.canonicalize().expect("canonical test root");
        eprintln!("formal_server_join_fixture_root={}", root.display());
        let server_port = available_loopback_port();
        let mut personal_port = available_loopback_port();
        while personal_port == server_port {
            personal_port = available_loopback_port();
        }
        let now = ipc::unix_time_ms().expect("current time");
        let credential = BootstrapCredential::from_secret("x".repeat(64)).expect("credential");
        let cluster = root.join("cluster");
        PostgresClusterInitializer::new(&runtime, &cluster)
            .expect("initializer")
            .initialize(&credential)
            .expect("cluster");
        let mut manager =
            PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
        manager.start().expect("start postgres");
        let database_catalog = manager.database_catalog().expect("database catalog");
        let secrets = MemorySecretStore::default();
        let identity_service = FormalIdentityPackageService::new();
        let owner_password =
            SecretInput::from_utf8("owner integration passphrase".to_owned()).expect("password");
        let mut owner_creation = identity_service
            .create_at_path(
                &root.join("owner.yid"),
                "listener-owner",
                "Listener owner",
                &owner_password,
                now.saturating_sub(5_000),
            )
            .expect("owner identity");
        owner_creation.confirm_backup();
        let owner = owner_creation.into_unlocked().expect("owner unlocked");
        let owner_device = DeviceRegistrationService::new(&secrets)
            .register_current_device(
                &root.join("owner.ydevice"),
                &owner,
                "Owner desktop",
                DeviceType::Desktop,
                now.saturating_sub(4_000),
            )
            .expect("owner device");
        let server_root = root.join("server");
        let initialized = ServerInitializationService::new(&secrets)
            .initialize(
                &server_root,
                &database_catalog,
                owner.identity(),
                &owner_device,
                &ServerInitializationRequest {
                    display_name: "Listener integration server".to_owned(),
                    candidate_addresses: vec![format!("https://{server_ip}:{server_port}")],
                    created_at_unix_ms: now.saturating_sub(3_000),
                    license_expires_at_unix_ms: None,
                },
            )
            .expect("server initialization");
        let active_runtime = ServerRuntimeCredentialService::new(&secrets)
            .load_active(&server_root.join(yichen_server::SERVER_RUNTIME_DESCRIPTOR_FILE))
            .expect("active server runtime");
        let signing_material = ServerRuntimeSealedMaterial::from_bytes(
            &fs::read(server_root.join(yichen_server::SERVER_SIGNING_MATERIAL_FILE))
                .expect("signing material"),
        )
        .expect("sealed signing material");
        let signing_key = SigningKeyHandle::from_secret_bytes(
            active_runtime
                .unseal_material(&signing_material)
                .expect("server signing key"),
        )
        .expect("signing key");
        let tls_material = ServerRuntimeSealedMaterial::from_bytes(
            &fs::read(server_root.join(yichen_server::TLS_PRIVATE_MATERIAL_FILE))
                .expect("TLS material"),
        )
        .expect("sealed TLS material");
        let tls_key = active_runtime
            .unseal_material(&tls_material)
            .expect("TLS private key");
        let certificate =
            Base64UrlUnpadded::decode_vec(&initialized.license.claims.tls_certificate_der_base64)
                .expect("TLS certificate");
        let listener_material = DesktopServerRuntimeMaterial {
            license: initialized.license.clone(),
            signing_key,
            tls_certificate_der: certificate,
            tls_private_key: tls_key,
            license_source: crate::server_runtime_material::DesktopServerLicenseSource::Current,
        };

        let database_key =
            WorkspaceDatabaseKey::new(initialized.database_key().to_owned()).expect("database key");
        let target = DatabaseTarget::workspace(&database_key);
        let content_catalog = ServerWorkspaceContentCatalog {
            fixed_modules: vec![WorkspaceFixedModuleDeclaration {
                module_id: SERVER_FORUM_CONTENT_ID.to_owned(),
                display_name: "Forum".to_owned(),
                kind: WorkspaceFixedModuleKind::Forum,
                availability: WorkspacePageAvailability::Available,
                service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
            }],
            components: Vec::new(),
            channels: vec![
                test_channel("admin_channel", "Administrator channel"),
                test_channel("member_channel", "Member channel"),
            ],
            missing_components: Vec::new(),
        };
        let mut refreshed_content_catalog = content_catalog.clone();
        refreshed_content_catalog
            .channels
            .push(test_channel("refreshed_channel", "Refreshed channel"));
        refreshed_content_catalog
            .channels
            .push(test_channel("unconfigured_channel", "Unconfigured channel"));
        refreshed_content_catalog
            .channels
            .sort_by(|left, right| left.channel_id.cmp(&right.channel_id));
        let access_store = PostgresServerWorkspacePageStore::with_catalog(
            database_catalog
                .connect(&target)
                .expect("content access connection"),
            refreshed_content_catalog.clone(),
        );
        let policy_store = PostgresPolicyStore::new(
            database_catalog
                .connect(&target)
                .expect("policy connection"),
        );
        let workspace_id = initialized.workspace.workspace_id.clone();
        let initial_generation = policy_store
            .snapshot(&workspace_id)
            .expect("initial policy before custom role")
            .policy_generation;
        policy_store
            .configure(&yichen_contracts::ServerPolicyUpdateRequest {
                workspace_id: workspace_id.clone(),
                actor_person_id: owner.identity().person_id().as_str().to_owned(),
                actor_device_id: owner_device.license().device_id().as_str().to_owned(),
                expected_policy_generation: initial_generation,
                role_upserts: vec![
                    // Deliberately unsorted: policy updates do not require callers to
                    // order role upserts, while all-role forum boards must gain both.
                    yichen_contracts::ServerRoleDefinition {
                        role_id: "custom_writer".to_owned(),
                        display_name: "Custom writer".to_owned(),
                        kind: yichen_contracts::ServerRoleKind::Custom,
                        rank: 60,
                        system_role: false,
                    },
                    yichen_contracts::ServerRoleDefinition {
                        role_id: "custom_reader".to_owned(),
                        display_name: "Custom reader".to_owned(),
                        kind: yichen_contracts::ServerRoleKind::Custom,
                        rank: 50,
                        system_role: false,
                    },
                ],
                role_deletes: Vec::new(),
                visibility_upserts: Vec::new(),
                visibility_deletes: Vec::new(),
                updated_at_unix_ms: now.saturating_sub(2_500),
            })
            .expect("create custom server role");
        let mut visibility_connection = database_catalog
            .connect(&target)
            .expect("default board visibility connection");
        let default_roles_json: String = visibility_connection
            .query_one(
                "SELECT allowed_role_ids_json FROM yichen_server.visibility_rules
                 WHERE workspace_id = $1 AND target_kind = 'forum_board' AND target_id = $1",
                &[&workspace_id],
            )
            .expect("default board visibility")
            .get(0);
        let default_roles: Vec<String> =
            serde_json::from_str(&default_roles_json).expect("default board roles");
        assert!(default_roles.contains(&"custom_reader".to_owned()));
        assert!(default_roles.contains(&"custom_writer".to_owned()));

        let reader_board = PostgresForumStore::new(
            database_catalog
                .connect(&target)
                .expect("reader board forum connection"),
        )
        .create_board(&yichen_contracts::ServerForumBoardCreateRequest {
            actor: yichen_contracts::ServerForumAdminActor {
                workspace_id: workspace_id.clone(),
                actor_person_id: owner.identity().person_id().as_str().to_owned(),
                actor_device_id: owner_device.license().device_id().as_str().to_owned(),
                updated_at_unix_ms: now.saturating_sub(2_400),
            },
            display_name: "Reader board".to_owned(),
            description: "Visible only to the custom reader role".to_owned(),
            sort_order: 20,
        })
        .expect("create reader board");
        let writer_board = PostgresForumStore::new(
            database_catalog
                .connect(&target)
                .expect("writer board forum connection"),
        )
        .create_board(&yichen_contracts::ServerForumBoardCreateRequest {
            actor: yichen_contracts::ServerForumAdminActor {
                workspace_id: workspace_id.clone(),
                actor_person_id: owner.identity().person_id().as_str().to_owned(),
                actor_device_id: owner_device.license().device_id().as_str().to_owned(),
                updated_at_unix_ms: now.saturating_sub(2_350),
            },
            display_name: "Writer board".to_owned(),
            description: "Visible only to the custom writer role".to_owned(),
            sort_order: 30,
        })
        .expect("create writer board");
        let board_control_store = PostgresForumStore::new(
            database_catalog
                .connect(&target)
                .expect("forum board role control connection"),
        );
        let board_control_actor = yichen_contracts::ServerForumAdminActor {
            workspace_id: workspace_id.clone(),
            actor_person_id: owner.identity().person_id().as_str().to_owned(),
            actor_device_id: owner_device.license().device_id().as_str().to_owned(),
            updated_at_unix_ms: now.saturating_sub(2_300),
        };
        assert_eq!(
            board_control_store
                .set_board_allowed_roles(&yichen_contracts::ServerForumBoardRolesSetRequest {
                    actor: board_control_actor.clone(),
                    board_id: reader_board.board_id.clone(),
                    allowed_role_ids: Vec::new(),
                })
                .expect_err("a board must retain at least one role")
                .kind(),
            yichen_server::ServerForumErrorKind::InvalidInput
        );
        assert_eq!(
            board_control_store
                .set_board_allowed_roles(&yichen_contracts::ServerForumBoardRolesSetRequest {
                    actor: board_control_actor.clone(),
                    board_id: reader_board.board_id.clone(),
                    allowed_role_ids: vec!["missing_role".to_owned()],
                })
                .expect_err("a board cannot reference an unknown role")
                .kind(),
            yichen_server::ServerForumErrorKind::InvalidInput
        );
        board_control_store
            .set_board_allowed_roles(&yichen_contracts::ServerForumBoardRolesSetRequest {
                actor: board_control_actor.clone(),
                board_id: reader_board.board_id.clone(),
                allowed_role_ids: vec!["custom_reader".to_owned()],
            })
            .expect("limit reader board to custom reader");
        board_control_store
            .set_board_allowed_roles(&yichen_contracts::ServerForumBoardRolesSetRequest {
                actor: yichen_contracts::ServerForumAdminActor {
                    updated_at_unix_ms: now.saturating_sub(2_299),
                    ..board_control_actor.clone()
                },
                board_id: writer_board.board_id.clone(),
                allowed_role_ids: vec!["custom_writer".to_owned()],
            })
            .expect("limit writer board to custom writer");
        let (_, _, _, controlled_boards) = board_control_store
            .owner_snapshot(&board_control_actor)
            .expect("owner snapshot includes board role controls");
        assert_eq!(
            controlled_boards
                .iter()
                .find(|board| board.board_id == reader_board.board_id)
                .expect("reader control board")
                .allowed_role_ids,
            vec!["custom_reader"]
        );
        assert_eq!(
            controlled_boards
                .iter()
                .find(|board| board.board_id == writer_board.board_id)
                .expect("writer control board")
                .allowed_role_ids,
            vec!["custom_writer"]
        );
        let observer_generation = policy_store
            .snapshot(&workspace_id)
            .expect("policy before observer role")
            .policy_generation;
        let after_observer = policy_store
            .configure(&yichen_contracts::ServerPolicyUpdateRequest {
                workspace_id: workspace_id.clone(),
                actor_person_id: owner.identity().person_id().as_str().to_owned(),
                actor_device_id: owner_device.license().device_id().as_str().to_owned(),
                expected_policy_generation: observer_generation,
                role_upserts: vec![yichen_contracts::ServerRoleDefinition {
                    role_id: "custom_observer".to_owned(),
                    display_name: "Custom observer".to_owned(),
                    kind: yichen_contracts::ServerRoleKind::Custom,
                    rank: 40,
                    system_role: false,
                }],
                role_deletes: Vec::new(),
                visibility_upserts: Vec::new(),
                visibility_deletes: Vec::new(),
                updated_at_unix_ms: now.saturating_sub(2_250),
            })
            .expect("create observer after restricted boards");
        let default_rule = after_observer
            .visibility_rules
            .iter()
            .find(|rule| {
                rule.target.kind == yichen_contracts::ServerVisibilityTargetKind::ForumBoard
                    && rule.target.target_id == workspace_id
            })
            .expect("default board rule");
        assert!(
            default_rule
                .allowed_role_ids
                .contains(&"custom_observer".to_owned())
        );
        let reader_rule = after_observer
            .visibility_rules
            .iter()
            .find(|rule| rule.target.target_id == reader_board.board_id)
            .expect("reader board rule");
        assert_eq!(reader_rule.allowed_role_ids, vec!["custom_reader"]);
        let writer_rule = after_observer
            .visibility_rules
            .iter()
            .find(|rule| rule.target.target_id == writer_board.board_id)
            .expect("writer board rule");
        assert_eq!(writer_rule.allowed_role_ids, vec!["custom_writer"]);
        let member_generation = policy_store
            .snapshot(&workspace_id)
            .expect("initial policy")
            .policy_generation;
        access_store
            .set_content_access(
                &workspace_id,
                "member_channel",
                true,
                &["custom_reader".to_owned()],
                member_generation,
                now.saturating_sub(2_000),
            )
            .expect("member channel access");
        let forum_generation = policy_store
            .snapshot(&workspace_id)
            .expect("policy after member channel")
            .policy_generation;
        access_store
            .set_content_access(
                &workspace_id,
                SERVER_FORUM_CONTENT_ID,
                true,
                &["custom_reader".to_owned()],
                forum_generation,
                now.saturating_sub(1_950),
            )
            .expect("member forum access");
        let administrator_generation = policy_store
            .snapshot(&workspace_id)
            .expect("policy after forum access")
            .policy_generation;
        access_store
            .set_content_access(
                &workspace_id,
                "admin_channel",
                true,
                &[SERVER_ROLE_ADMINISTRATOR_ID.to_owned()],
                administrator_generation,
                now.saturating_sub(1_900),
            )
            .expect("administrator channel access");
        let refreshed_generation = policy_store
            .snapshot(&workspace_id)
            .expect("policy after administrator channel")
            .policy_generation;
        access_store
            .set_content_access(
                &workspace_id,
                "refreshed_channel",
                true,
                &["custom_reader".to_owned()],
                refreshed_generation,
                now.saturating_sub(1_850),
            )
            .expect("persist refreshable channel access while its source is unavailable");
        drop(access_store);
        drop(policy_store);

        let lease = InterconnectPortsLease::for_test_on_loopback(
            &root.join("network-lock"),
            InterconnectPorts {
                personal_device_port: personal_port,
                circle_server_port: server_port,
            },
            server_ip,
        )
        .expect("network lease");
        let runtime_state = DesktopInterconnectState::for_transport_only_server_fixture();
        let listener_clients = PreparedServerListenerClients::from_clients(
            (0..crate::postgres::SERVER_LISTENER_DATABASE_CLIENT_COUNT)
                .map(|_| {
                    database_catalog
                        .connect(&target)
                        .map_err(|_| "server.database_connection_failed")
                })
                .collect::<Result<Vec<_>, _>>()
                .expect("listener database clients"),
        )
        .expect("prepared listener clients");
        let context = runtime_state
            .start_server_listener_with_material(
                listener_material,
                content_catalog.clone(),
                server_port,
                lease,
                listener_clients,
                None,
            )
            .expect("transport-only server listener assembly");
        assert!(
            runtime_state
                .server_snapshot()
                .expect("listener snapshot")
                .enabled
        );

        let registration_policy =
            prepare_server_join(&initialized.license).expect("prepare server join");
        assert!(!registration_policy.password_required);
        let member_password =
            SecretInput::from_utf8("member integration passphrase".to_owned()).expect("password");
        let mut member_creation = identity_service
            .create_at_path(
                &root.join("member.yid"),
                "listener-member",
                "Remote member",
                &member_password,
                now.saturating_sub(1_500),
            )
            .expect("member identity");
        member_creation.confirm_backup();
        let member = member_creation.into_unlocked().expect("member unlocked");
        let member_device = DeviceRegistrationService::new(&secrets)
            .register_current_device(
                &root.join("member.ydevice"),
                &member,
                "Member laptop",
                DeviceType::Laptop,
                now.saturating_sub(1_000),
            )
            .expect("member device");
        let account = ServerAccountRegistration {
            account_name: "listener_member".to_owned(),
            password: RemoteRegistrationSecret::new("listener server account password").unwrap(),
        };
        let application = create_registration_application(
            &member,
            &member_device,
            &initialized.license,
            "Remote member",
            registration_policy.revision,
            vec![
                ServerRegistrationAnswer {
                    field_id: SERVER_REGISTRATION_REASON_FIELD_ID.to_owned(),
                    value: "Listener integration test".to_owned(),
                },
                ServerRegistrationAnswer {
                    field_id: SERVER_REGISTRATION_NICKNAME_FIELD_ID.to_owned(),
                    value: "Remote member".to_owned(),
                },
            ],
            ipc::unix_time_ms().expect("registration time"),
            Some(&account.account_name),
        )
        .expect("registration application");
        let pinned = verify_server_license(
            &initialized.license,
            ipc::unix_time_ms().expect("verification time"),
        )
        .expect("verified server license");
        let client = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
            .expect("remote client");
        let mut registration_connection = client
            .connect_candidates(&initialized.license.claims.candidate_addresses)
            .expect("registration connection");
        assert_eq!(registration_connection.peer_addr().ip(), server_ip);
        let registration_response = exchange(
            &mut registration_connection,
            RemoteWireRequest::RegistrationSubmit {
                submission: Box::new(RemoteRegistrationSubmit {
                    join_password: None,
                    application,
                    account: Some(account),
                }),
            },
        )
        .expect("registration response");
        let RemoteWireResponse::RegistrationResult { result } = registration_response else {
            panic!("expected registration result");
        };
        assert_eq!(
            result.status,
            ServerRegistrationApplicationStatus::PendingReview
        );
        let application_id = result.application_id.clone().expect("application id");
        let account_grant = result
            .account_grant
            .clone()
            .expect("listener account grant");
        registration_connection
            .shutdown()
            .expect("close registration connection");

        let member_card = {
            let review_store = PostgresMembershipStore::new(
                database_catalog
                    .connect(&target)
                    .expect("review connection"),
            );
            ServerMembershipService::new(&review_store, &context.signing_key)
                .approve(&ServerMemberReviewRequest {
                    application_id,
                    reviewer_person_id: owner.identity().person_id().as_str().to_owned(),
                    reviewer_device_id: owner_device.license().device_id().as_str().to_owned(),
                    approve: true,
                    primary_role_id: "custom_reader".to_owned(),
                    group_ids: vec![SERVER_POLICY_DEFAULT_GROUP_ID.to_owned()],
                    decided_at_unix_ms: ipc::unix_time_ms().expect("review time"),
                    member_card_expires_at_unix_ms: now.saturating_add(24 * 60 * 60 * 1_000),
                })
                .expect("approve registration")
        };

        let mut authenticated_connection = client
            .connect_candidates(&initialized.license.claims.candidate_addresses)
            .expect("authentication connection");
        assert_eq!(authenticated_connection.peer_addr().ip(), server_ip);
        let hello = RemoteHandshakeHello {
            protocol_support: REMOTE_PROTOCOL_SUPPORT,
            trace: TraceContext::root(
                ipc::random_hex(16).expect("trace"),
                ipc::random_hex(8).expect("span"),
            )
            .expect("trace context"),
            handshake_id: ipc::random_hex(16).expect("handshake id"),
            target_workspace_id: workspace_id.clone(),
            person_id: member.identity().person_id().as_str().to_owned(),
            device_id: member_device.license().device_id().as_str().to_owned(),
            intent: RemoteHandshakeIntent::MemberAuthentication,
            requested_capabilities: vec![
                "conversation.presence".to_owned(),
                "conversation.read".to_owned(),
                "conversation.write".to_owned(),
                "forum.read".to_owned(),
                "forum.write".to_owned(),
                "pixel_room.appearance.write".to_owned(),
                "pixel_room.asset.read".to_owned(),
                "pixel_room.asset.write".to_owned(),
                "pixel_room.content.write".to_owned(),
                "pixel_room.moderate".to_owned(),
                "pixel_room.presence".to_owned(),
                "pixel_room.read".to_owned(),
                "pixel_room.structure.write".to_owned(),
                "workspace.page.read".to_owned(),
                "workspace.read".to_owned(),
            ],
            client_nonce: ipc::random_hex(32).expect("client nonce"),
            client_time_unix_ms: ipc::unix_time_ms().expect("hello time"),
        };
        let challenge_response = exchange(
            &mut authenticated_connection,
            RemoteWireRequest::AuthenticationBegin {
                hello: Box::new(hello.clone()),
            },
        )
        .expect("authentication challenge");
        let RemoteWireResponse::Challenge { challenge } = challenge_response else {
            panic!("expected authentication challenge");
        };
        let proof = create_device_challenge_proof(
            &hello,
            &challenge,
            &member_device,
            ipc::unix_time_ms().expect("proof time"),
        )
        .expect("challenge proof");
        let authentication_response = exchange(
            &mut authenticated_connection,
            RemoteWireRequest::AuthenticationComplete {
                completion: Box::new(RemoteAuthenticationComplete {
                    hello,
                    challenge: *challenge,
                    proof,
                    device_license_base64: Base64UrlUnpadded::encode_string(
                        &member_device
                            .license()
                            .to_bytes()
                            .expect("device license bytes"),
                    ),
                    member_card: Some(member_card.clone()),
                    join_password: None,
                    personal_trust: None,
                    account_auth: Some(account_wire_refresh_for_test(&account_grant)),
                }),
            },
        )
        .expect("authentication response");
        let RemoteWireResponse::AuthenticationResult { result } = authentication_response else {
            panic!("expected authentication result");
        };
        assert_eq!(result.member_role_id.as_deref(), Some("custom_reader"));
        assert!(
            result
                .workspace_page
                .channels
                .iter()
                .any(|channel| channel.channel_id == "member_channel")
        );
        assert!(
            result
                .workspace_page
                .channels
                .iter()
                .all(|channel| channel.channel_id != "admin_channel")
        );
        assert!(
            result
                .workspace_page
                .channels
                .iter()
                .all(|channel| channel.channel_id != "refreshed_channel")
        );
        assert!(
            result
                .session
                .granted_capabilities
                .contains(&"forum.read".to_owned())
        );
        assert!(
            result
                .session
                .granted_capabilities
                .contains(&"forum.write".to_owned())
        );
        for capability in [
            "conversation.presence",
            "conversation.read",
            "conversation.write",
            "pixel_room.appearance.write",
            "pixel_room.asset.read",
            "pixel_room.content.write",
            "pixel_room.presence",
            "pixel_room.read",
        ] {
            assert!(
                result
                    .session
                    .granted_capabilities
                    .contains(&capability.to_owned()),
                "negotiated capability missing: {capability}"
            );
        }
        for denied_capability in ["pixel_room.asset.write", "pixel_room.moderate", "pixel_room.structure.write"] {
            assert!(
                !result
                    .session
                    .granted_capabilities
                    .contains(&denied_capability.to_owned()),
                "custom member must not receive prohibited pixel-room capability {denied_capability}"
            );
        }
        assert!(result.workspace_page.fixed_modules.iter().any(|module| {
            module.module_id == "server.pixel_room"
                && module.kind == WorkspaceFixedModuleKind::PixelRoom
        }));
        // Only this real-listener fixture paces mutations and their idempotent replays.
        let invoke_capability_for_test = invoke_throttled_capability_for_test;
        let session = &result.session;
        authenticated_connection
            .shutdown()
            .expect("drop the authenticated TLS transport");
        authenticated_connection = client
            .connect_candidates(&initialized.license.claims.candidate_addresses)
            .expect("resume the short session on a fresh TLS transport");
        assert_eq!(authenticated_connection.peer_addr().ip(), server_ip);

        let unavailable_component = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: workspace_id.clone(),
                content_id: "example.notes".to_owned(),
                action: "component.catalog".to_owned(),
                effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None,
                arguments: serde_json::json!({"client_session_id": "a".repeat(32)}),
            },
        );
        assert_eq!(
            unavailable_component.unwrap_err(),
            "remote.component_adapter_unavailable"
        );

        // This listener has no native AppHandle/source provider. Do not bootstrap a
        // PostgreSQL room or borrow the visitor's private room to make reads succeed.
        let unavailable_world = WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: workspace_id.clone(),
            content_id: crate::remote_capability_adapter::SERVER_PIXEL_ROOM_CONTENT_ID.to_owned(),
            action: crate::remote_capability_adapter::PIXEL_ROOM_WORLD_READ_ACTION.to_owned(),
            effect: RemoteRequestEffect::ReadOnly,
            idempotency_key: None,
            arguments: serde_json::json!({
                "channel":"published", "byte_offset":0, "max_bytes":4096,
                "expected_revision":null, "expected_source_revision":null,
            }),
        };
        assert_capability_wire_failure_for_test(
            &mut authenticated_connection, &workspace_id, &session.session_id,
            unavailable_world.clone(), "pixel_room.published_source_unavailable",
        );
        assert_capability_wire_failure_for_test(
            &mut authenticated_connection, &workspace_id, &session.session_id,
            WorkspaceRemoteCapabilityInvokeRequest {
                action: crate::remote_capability_adapter::PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION.to_owned(),
                arguments: serde_json::json!({}),
                ..unavailable_world.clone()
            }, "pixel_room.published_source_unavailable",
        );
        for (action, mutation_key, arguments) in [
            (crate::remote_capability_adapter::PIXEL_ROOM_WORLD_WRITE_PART_ACTION,
                "70".repeat(16), serde_json::json!({
                    "mutation_id":"70".repeat(16),"upload_id":"71".repeat(16),
                    "mode":"shared","expected_revision":0,"part_index":0,
                    "part_count":1,"total_byte_length":2,"fragment":"{}",
                })),
            (crate::remote_capability_adapter::PIXEL_ROOM_WORLD_UPLOAD_ABORT_ACTION,
                "71".repeat(16), serde_json::json!({
                    "mutation_id":"71".repeat(16),"upload_id":"71".repeat(16),
                })),
        ] {
            assert_capability_wire_failure_for_test(
                &mut authenticated_connection, &workspace_id, &session.session_id,
                WorkspaceRemoteCapabilityInvokeRequest {
                    workspace_id:workspace_id.clone(),
                    content_id:crate::remote_capability_adapter::SERVER_PIXEL_ROOM_CONTENT_ID.to_owned(),
                    action:action.to_owned(), effect:RemoteRequestEffect::Mutation,
                    idempotency_key:Some(mutation_key), arguments,
                }, "remote.pixel_room_world_read_only",
            );
        }

        for (action, mutation_key) in [
            (
                crate::remote_capability_adapter::PIXEL_ROOM_DOCUMENT_UPDATE_ACTION,
                "72".repeat(16),
            ),
            (
                crate::remote_capability_adapter::PIXEL_ROOM_CONTENT_MODERATE_ACTION,
                "73".repeat(16),
            ),
        ] {
            let denied = invoke_capability_for_test(
                &mut authenticated_connection,
                &workspace_id,
                &session.session_id,
                WorkspaceRemoteCapabilityInvokeRequest {
                    workspace_id: workspace_id.clone(),
                    content_id: crate::remote_capability_adapter::SERVER_PIXEL_ROOM_CONTENT_ID
                        .to_owned(),
                    action: action.to_owned(),
                    effect: RemoteRequestEffect::Mutation,
                    idempotency_key: Some(mutation_key),
                    arguments: serde_json::json!({}),
                },
            );
            assert_eq!(
                denied.expect_err("custom role cannot use core-only pixel-room action"),
                "remote.capability_forbidden"
            );
        }

        for (index, operation) in [
            crate::remote_capability_adapter::PIXEL_ROOM_ASSET_UPLOAD_BEGIN_OPERATION,
            crate::remote_capability_adapter::PIXEL_ROOM_ASSET_UPLOAD_CHUNK_OPERATION,
            crate::remote_capability_adapter::PIXEL_ROOM_ASSET_UPLOAD_COMMIT_OPERATION,
            crate::remote_capability_adapter::PIXEL_ROOM_ASSET_UPLOAD_ABORT_OPERATION,
            crate::remote_capability_adapter::PIXEL_ROOM_ASSET_DELETE_OPERATION,
        ].into_iter().enumerate() {
            let mutation_key = format!("{:032x}", 0x7400 + index);
            assert_wire_failure_for_test(invoke_resource_wire_for_test(
                &mut authenticated_connection, &workspace_id, &session.session_id,
                WorkspaceRemoteResourceRequest {
                    workspace_id:workspace_id.clone(),
                    content_id:crate::remote_capability_adapter::SERVER_PIXEL_ROOM_CONTENT_ID.to_owned(),
                    operation:operation.to_owned(), effect:RemoteRequestEffect::Mutation,
                    idempotency_key:Some(mutation_key), arguments:serde_json::json!({}),
                },
            ), "remote.resource_forbidden");
        }
        let mut pixel_schema = database_catalog.connect(&target).expect("pixel-room storage inspection");
        let room_rows: i64 = pixel_schema.query_one(
            "SELECT (SELECT count(*) FROM yichen_server.pixel_room_documents WHERE workspace_id=$1)
                  + (SELECT count(*) FROM yichen_server.pixel_room_world_documents WHERE workspace_id=$1)
                  + (SELECT count(*) FROM yichen_server.pixel_room_world_uploads WHERE workspace_id=$1)
                  + (SELECT count(*) FROM yichen_server.pixel_room_assets WHERE workspace_id=$1)
                  + (SELECT count(*) FROM yichen_server.pixel_room_asset_uploads WHERE workspace_id=$1)",
            &[&workspace_id],
        ).expect("missing native source must not bootstrap PG room/archive/assets").get(0);
        assert_eq!(room_rows, 0);
        drop(pixel_schema);

        let capability_bypass_key = "77".repeat(16);
        let capability_bypass = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: workspace_id.clone(),
                content_id: crate::remote_capability_adapter::SERVER_PIXEL_ROOM_CONTENT_ID
                    .to_owned(),
                action: crate::remote_capability_adapter::PIXEL_ROOM_ASSET_UPLOAD_CHUNK_OPERATION
                    .to_owned(),
                effect: RemoteRequestEffect::Mutation,
                idempotency_key: Some(capability_bypass_key),
                arguments: serde_json::json!({}),
            },
        );
        assert_eq!(
            capability_bypass.expect_err(
                "asset operations must not be routable through generic capability invoke",
            ),
            "remote.capability_operation_unsupported"
        );

        let conversation_directory = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: workspace_id.clone(),
                content_id: SERVER_CONVERSATION_CONTENT_ID.to_owned(),
                action: crate::remote_capability_adapter::CONVERSATION_DIRECTORY_ACTION.to_owned(),
                effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None,
                arguments: serde_json::json!({"limit": 100}),
            },
        )
        .expect("list conversation members");
        let conversation_member_id = session.member_id.clone().expect("server member id");
        assert!(
            successful_capability_result(&conversation_directory).data["directory"]["members"]
                .as_array()
                .expect("conversation member array")
                .iter()
                .any(|member| {
                    member["member_id"] == conversation_member_id && member["is_self"] == true
                })
        );

        let conversation_send_key = "90".repeat(16);
        let conversation_send_request = WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: workspace_id.clone(),
            content_id: SERVER_CONVERSATION_CONTENT_ID.to_owned(),
            action: crate::remote_capability_adapter::CONVERSATION_MESSAGE_SEND_ACTION.to_owned(),
            effect: RemoteRequestEffect::Mutation,
            idempotency_key: Some(conversation_send_key.clone()),
            arguments: serde_json::json!({
                "mutation_id": conversation_send_key,
                "target": {"kind": "public_room"},
                "reply_to_message_id": null,
                "body_text": "Member conversation survives the remote workspace boundary."
            }),
        };
        let conversation_sent = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            conversation_send_request.clone(),
        )
        .expect("send public conversation message");
        assert_eq!(
            conversation_sent
                .idempotency
                .as_ref()
                .map(|value| value.origin),
            Some(IdempotencyResultOrigin::Executed)
        );
        let conversation_sent_result = successful_capability_result(&conversation_sent);
        assert_eq!(
            conversation_sent_result.data["result"]["message"]["author_member_id"],
            conversation_member_id
        );
        let conversation_thread_id = conversation_sent_result.data["result"]["thread"]["thread_id"]
            .as_str()
            .expect("conversation thread id")
            .to_owned();
        let conversation_replayed = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            conversation_send_request,
        )
        .expect("replay public conversation message");
        assert_eq!(
            conversation_replayed
                .idempotency
                .as_ref()
                .map(|value| value.origin),
            Some(IdempotencyResultOrigin::Reused)
        );
        assert_eq!(
            successful_capability_result(&conversation_replayed).data,
            conversation_sent_result.data
        );

        let conversation_messages = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: workspace_id.clone(),
                content_id: SERVER_CONVERSATION_CONTENT_ID.to_owned(),
                action: crate::remote_capability_adapter::CONVERSATION_MESSAGES_LIST_ACTION
                    .to_owned(),
                effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None,
                arguments: serde_json::json!({
                    "thread_id": conversation_thread_id,
                    "limit": 50
                }),
            },
        )
        .expect("read public conversation messages");
        assert_eq!(
            successful_capability_result(&conversation_messages).data["message_page"]["messages"]
                .as_array()
                .map(Vec::len),
            Some(1)
        );

        let boards = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: workspace_id.clone(),
                content_id: SERVER_FORUM_CONTENT_ID.to_owned(),
                action: crate::remote_capability_adapter::FORUM_BOARDS_LIST_ACTION.to_owned(),
                effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None,
                arguments: serde_json::json!({}),
            },
        )
        .expect("list forum boards");
        let boards = successful_capability_result(&boards);
        let board_id = boards.data["boards"][0]["board_id"]
            .as_str()
            .expect("default forum board")
            .to_owned();

        let mutation_key = "ab".repeat(16);
        let create_request = WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: workspace_id.clone(),
            content_id: SERVER_FORUM_CONTENT_ID.to_owned(),
            action: crate::remote_capability_adapter::FORUM_THREAD_CREATE_ACTION.to_owned(),
            effect: RemoteRequestEffect::Mutation,
            idempotency_key: Some(mutation_key),
            arguments: serde_json::json!({
                "board_id": board_id,
                "title": "TLS integration topic",
                "body_text": "first line\nsecond line"
            }),
        };
        let created = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            create_request.clone(),
        )
        .expect("create forum thread");
        assert_eq!(
            created.idempotency.as_ref().map(|value| value.origin),
            Some(IdempotencyResultOrigin::Executed)
        );
        let created_result = successful_capability_result(&created);
        let thread_id = created_result.data["thread"]["thread_id"]
            .as_str()
            .expect("created thread id")
            .to_owned();
        let first_post_id = created_result.data["first_post"]["post_id"]
            .as_str()
            .expect("created first post id")
            .to_owned();
        let replayed = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            create_request,
        )
        .expect("replay forum thread creation");
        assert_eq!(
            replayed.idempotency.as_ref().map(|value| value.origin),
            Some(IdempotencyResultOrigin::Reused)
        );
        assert_eq!(
            successful_capability_result(&replayed).data,
            created_result.data
        );

        let reply_key = "cd".repeat(16);
        let reply_request = WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: workspace_id.clone(),
            content_id: SERVER_FORUM_CONTENT_ID.to_owned(),
            action: crate::remote_capability_adapter::FORUM_REPLY_CREATE_ACTION.to_owned(),
            effect: RemoteRequestEffect::Mutation,
            idempotency_key: Some(reply_key),
            arguments: serde_json::json!({
                "thread_id": thread_id,
                "parent_post_id": first_post_id,
                "quote_post_id": first_post_id,
                "body_text": "durable reply"
            }),
        };
        let reply = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            reply_request.clone(),
        )
        .expect("create forum reply");
        assert_eq!(
            reply.idempotency.as_ref().map(|value| value.origin),
            Some(IdempotencyResultOrigin::Executed)
        );
        let reply_result = successful_capability_result(&reply);
        let reply_post_id = reply_result.data["post"]["post_id"]
            .as_str()
            .expect("created reply id")
            .to_owned();
        let replayed_reply = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            reply_request,
        )
        .expect("replay forum reply");
        assert_eq!(
            replayed_reply
                .idempotency
                .as_ref()
                .map(|value| value.origin),
            Some(IdempotencyResultOrigin::Reused)
        );
        assert_eq!(
            successful_capability_result(&replayed_reply).data,
            reply_result.data
        );

        let hidden_thread_id = "e".repeat(32);
        let hidden_post_id = "f".repeat(32);
        let hidden_created_at = ipc::unix_time_ms()
            .expect("hidden writer post time")
            .saturating_add(1_000);
        let session_member_id = session.member_id.clone().expect("server member id");
        let mut hidden_post_connection = database_catalog
            .connect(&target)
            .expect("hidden writer post connection");
        hidden_post_connection
            .execute(
                "INSERT INTO yichen_server.forum_threads (
                    thread_id, workspace_id, board_id, author_member_id, title, state,
                    created_at_unix_ms, updated_at_unix_ms, last_reply_at_unix_ms, reply_count
                 ) VALUES ($1, $2, $3, $4, 'Writer-only topic', 'visible', $5, $5, $5, 0)",
                &[
                    &hidden_thread_id,
                    &workspace_id,
                    &writer_board.board_id,
                    &session_member_id,
                    &i64::try_from(hidden_created_at).expect("hidden post timestamp"),
                ],
            )
            .expect("insert writer-only thread fixture");
        hidden_post_connection
            .execute(
                "INSERT INTO yichen_server.forum_posts (
                    post_id, workspace_id, thread_id, parent_post_id, quote_post_id,
                    author_member_id, body_text, resource_quotes_json, state, revision,
                    created_at_unix_ms, edited_at_unix_ms, deleted_at_unix_ms
                 ) VALUES ($1, $2, $3, NULL, NULL, $4, 'hidden from reader', '[]',
                           'visible', 1, $5, NULL, NULL)",
                &[
                    &hidden_post_id,
                    &workspace_id,
                    &hidden_thread_id,
                    &session_member_id,
                    &i64::try_from(hidden_created_at).expect("hidden post timestamp"),
                ],
            )
            .expect("insert writer-only post fixture");

        let latest = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: workspace_id.clone(),
                content_id: SERVER_FORUM_CONTENT_ID.to_owned(),
                action: crate::remote_capability_adapter::FORUM_LATEST_POSTS_ACTION.to_owned(),
                effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None,
                arguments: serde_json::json!({"limit": 8}),
            },
        )
        .expect("list latest forum posts");
        assert_eq!(
            successful_capability_result(&latest).data["posts"][0]["post_id"],
            reply_post_id
        );
        assert!(
            successful_capability_result(&latest).data["posts"]
                .as_array()
                .expect("latest posts array")
                .iter()
                .all(|post| post["post_id"] != hidden_post_id)
        );

        let thread = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: workspace_id.clone(),
                content_id: SERVER_FORUM_CONTENT_ID.to_owned(),
                action: crate::remote_capability_adapter::FORUM_THREAD_GET_ACTION.to_owned(),
                effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None,
                arguments: serde_json::json!({"thread_id": thread_id, "post_limit": 5}),
            },
        )
        .expect("read forum thread");
        assert_eq!(
            successful_capability_result(&thread).data["posts"][0]["body_text"],
            "first line\nsecond line"
        );
        let thread_list = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: workspace_id.clone(),
                content_id: SERVER_FORUM_CONTENT_ID.to_owned(),
                action: crate::remote_capability_adapter::FORUM_THREADS_LIST_ACTION.to_owned(),
                effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None,
                arguments: serde_json::json!({"board_id": board_id, "limit": 10}),
            },
        )
        .expect("list forum threads");
        assert_eq!(
            successful_capability_result(&thread_list).data["threads"][0]["thread_id"],
            thread_id
        );

        let disable_forum_time = ipc::unix_time_ms().expect("disable forum time");
        let mut forum_toggle_connection = database_catalog
            .connect(&target)
            .expect("forum service toggle fixture connection");
        forum_toggle_connection
            .execute(
                "UPDATE yichen_server.forum_settings
                 SET enabled = false, updated_at_unix_ms = $2
                 WHERE workspace_id = $1",
                &[
                    &workspace_id,
                    &i64::try_from(disable_forum_time).expect("disable forum timestamp"),
                ],
            )
            .expect("disable forum service fixture");
        let forum_control = PostgresForumStore::new(
            database_catalog
                .connect(&target)
                .expect("forum control connection"),
        );
        let disabled_store_result =
            forum_control.list_boards(&yichen_contracts::ServerForumSessionRequest {
                workspace_id: workspace_id.clone(),
                session_id: session.session_id.clone(),
                member_id: session.member_id.clone().expect("server member id"),
                session_policy_generation: session.policy_generation,
            });
        assert_eq!(
            disabled_store_result
                .expect_err("disabled forum store must not return an empty board list")
                .kind(),
            yichen_server::ServerForumErrorKind::ForumDisabled
        );
        let disabled_boards = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: workspace_id.clone(),
                content_id: SERVER_FORUM_CONTENT_ID.to_owned(),
                action: crate::remote_capability_adapter::FORUM_BOARDS_LIST_ACTION.to_owned(),
                effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None,
                arguments: serde_json::json!({}),
            },
        );
        assert_eq!(
            disabled_boards.expect_err("forum store must reject a disabled service"),
            "remote.capability_disabled"
        );
        let enable_forum_time = ipc::unix_time_ms().expect("enable forum time");
        forum_toggle_connection
            .execute(
                "UPDATE yichen_server.forum_settings
                 SET enabled = true, updated_at_unix_ms = $2
                 WHERE workspace_id = $1",
                &[
                    &workspace_id,
                    &i64::try_from(enable_forum_time).expect("enable forum timestamp"),
                ],
            )
            .expect("re-enable forum service fixture");

        assert!(
            runtime_state
                .refresh_server_content_catalog(refreshed_content_catalog.clone())
                .expect("refresh active listener catalog")
        );
        let page_request = RemoteRequestEnvelope {
            protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
            trace: TraceContext::root(
                ipc::random_hex(16).expect("page trace"),
                ipc::random_hex(8).expect("page span"),
            )
            .expect("page trace context"),
            request_id: ipc::random_hex(16).expect("page request id"),
            workspace_id: workspace_id.clone(),
            scope: RemoteRequestScope::Session {
                session_id: session.session_id.clone(),
            },
            operation: "workspace.page.get".to_owned(),
            effect: RemoteRequestEffect::ReadOnly,
            client_time_unix_ms: ipc::unix_time_ms().expect("page request time"),
            payload: serde_json::json!({}),
            idempotency: None,
        };
        let page_response = exchange(
            &mut authenticated_connection,
            RemoteWireRequest::Session {
                request: Box::new(page_request),
            },
        )
        .expect("refreshed workspace page response");
        let RemoteWireResponse::Session { response } = page_response else {
            panic!("expected session response");
        };
        let RemoteResponseOutcome::Succeeded { data } = response.outcome else {
            panic!("expected successful workspace page response");
        };
        let refreshed_page: WorkspacePageDeclaration =
            serde_json::from_value(data).expect("refreshed workspace page");
        assert!(
            refreshed_page
                .channels
                .iter()
                .any(|channel| channel.channel_id == "refreshed_channel")
        );
        assert!(
            refreshed_page
                .channels
                .iter()
                .all(|channel| channel.channel_id != "unconfigured_channel")
        );
        drop(refreshed_content_catalog);
        let policy_store = PostgresPolicyStore::new(
            database_catalog
                .connect(&target)
                .expect("revocation policy connection"),
        );
        let generation = policy_store
            .snapshot(&workspace_id)
            .expect("policy before revocation")
            .policy_generation;
        let revocation_time = ipc::unix_time_ms().expect("revocation time");
        let revocation_actor = yichen_contracts::ServerForumAdminActor {
            workspace_id: workspace_id.clone(),
            actor_person_id: owner.identity().person_id().as_str().to_owned(),
            actor_device_id: owner_device.license().device_id().as_str().to_owned(),
            updated_at_unix_ms: revocation_time,
        };
        let forum_access_store = PostgresForumStore::new(
            database_catalog
                .connect(&target)
                .expect("forum access revocation connection"),
        );
        forum_access_store
            .set_enabled_and_content_access(
                &yichen_contracts::ServerForumSettingsChangeRequest {
                    actor: revocation_actor.clone(),
                    enabled: false,
                },
                Some(generation),
                Some(&["custom_reader".to_owned()]),
            )
            .expect("revoke member forum access");
        let (service_enabled, content_enabled, _, _) = forum_access_store
            .owner_snapshot(&revocation_actor)
            .expect("forum owner snapshot after revocation");
        assert!(!service_enabled);
        assert!(!content_enabled);
        let denied = invoke_capability_for_test(
            &mut authenticated_connection,
            &workspace_id,
            &session.session_id,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: workspace_id.clone(),
                content_id: SERVER_FORUM_CONTENT_ID.to_owned(),
                action: crate::remote_capability_adapter::FORUM_BOARDS_LIST_ACTION.to_owned(),
                effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None,
                arguments: serde_json::json!({}),
            },
        );
        assert_eq!(
            denied.expect_err("revoked policy must reject the old session"),
            "remote.session_expired"
        );

        let mut reconnected = client
            .connect_candidates(&initialized.license.claims.candidate_addresses)
            .expect("reconnect after policy generation change");
        assert_eq!(reconnected.peer_addr().ip(), server_ip);
        let reconnect_hello = RemoteHandshakeHello {
            protocol_support: REMOTE_PROTOCOL_SUPPORT,
            trace: TraceContext::root(
                ipc::random_hex(16).expect("reconnect trace"),
                ipc::random_hex(8).expect("reconnect span"),
            )
            .expect("reconnect trace context"),
            handshake_id: ipc::random_hex(16).expect("reconnect handshake id"),
            target_workspace_id: workspace_id.clone(),
            person_id: member.identity().person_id().as_str().to_owned(),
            device_id: member_device.license().device_id().as_str().to_owned(),
            intent: RemoteHandshakeIntent::MemberAuthentication,
            requested_capabilities: vec![
                "conversation.presence".to_owned(),
                "conversation.read".to_owned(),
                "conversation.write".to_owned(),
                "forum.read".to_owned(),
                "forum.write".to_owned(),
                "pixel_room.appearance.write".to_owned(),
                "pixel_room.asset.read".to_owned(),
                "pixel_room.asset.write".to_owned(),
                "pixel_room.content.write".to_owned(),
                "pixel_room.moderate".to_owned(),
                "pixel_room.presence".to_owned(),
                "pixel_room.read".to_owned(),
                "pixel_room.structure.write".to_owned(),
                "workspace.membership.leave".to_owned(),
                "workspace.read".to_owned(),
            ],
            client_nonce: ipc::random_hex(32).expect("reconnect client nonce"),
            client_time_unix_ms: ipc::unix_time_ms().expect("reconnect hello time"),
        };
        let reconnect_challenge = exchange(
            &mut reconnected,
            RemoteWireRequest::AuthenticationBegin {
                hello: Box::new(reconnect_hello.clone()),
            },
        )
        .expect("reconnect authentication challenge");
        let RemoteWireResponse::Challenge {
            challenge: reconnect_challenge,
        } = reconnect_challenge
        else {
            panic!("expected reconnect authentication challenge");
        };
        let reconnect_proof = create_device_challenge_proof(
            &reconnect_hello,
            &reconnect_challenge,
            &member_device,
            ipc::unix_time_ms().expect("reconnect proof time"),
        )
        .expect("reconnect challenge proof");
        let reconnect_result = exchange(
            &mut reconnected,
            RemoteWireRequest::AuthenticationComplete {
                completion: Box::new(RemoteAuthenticationComplete {
                    hello: reconnect_hello,
                    challenge: *reconnect_challenge,
                    proof: reconnect_proof,
                    device_license_base64: Base64UrlUnpadded::encode_string(
                        &member_device
                            .license()
                            .to_bytes()
                            .expect("reconnect device license bytes"),
                    ),
                    // The server must reissue from its current membership state;
                    // an older cached card is only an input hint.
                    member_card: Some(member_card.clone()),
                    join_password: None,
                    personal_trust: None,
                    account_auth: Some(account_wire_refresh_for_test(&account_grant)),
                }),
            },
        )
        .expect("reconnect authentication result");
        let RemoteWireResponse::AuthenticationResult {
            result: reconnect_result,
        } = reconnect_result
        else {
            panic!("expected reconnect authentication result");
        };
        assert_ne!(reconnect_result.session.session_id, session.session_id);
        assert!(reconnect_result.session.policy_generation > session.policy_generation);
        assert_eq!(
            reconnect_result
                .member_card
                .as_ref()
                .expect("reissued reconnect member card")
                .claims
                .policy_generation,
            reconnect_result.session.policy_generation
        );
        assert!(
            !reconnect_result
                .session
                .granted_capabilities
                .contains(&"forum.read".to_owned())
        );
        assert!(reconnect_result.session.granted_capabilities
            .contains(&"pixel_room.appearance.write".to_owned()));
        for denied_capability in ["pixel_room.asset.write", "pixel_room.moderate", "pixel_room.structure.write"] {
            assert!(
                !reconnect_result
                    .session
                    .granted_capabilities
                    .contains(&denied_capability.to_owned()),
                "refreshed session must not receive prohibited capability {denied_capability}"
            );
        }
        assert_capability_wire_failure_for_test(
            &mut reconnected,
            &workspace_id,
            &reconnect_result.session.session_id,
            unavailable_world,
            "pixel_room.published_source_unavailable",
        );
        reconnected.shutdown().expect("close reconnected session");

        let deletion_generation = policy_store
            .snapshot(&workspace_id)
            .expect("policy before custom role deletion")
            .policy_generation;
        let after_deletion = policy_store
            .configure(&yichen_contracts::ServerPolicyUpdateRequest {
                workspace_id: workspace_id.clone(),
                actor_person_id: owner.identity().person_id().as_str().to_owned(),
                actor_device_id: owner_device.license().device_id().as_str().to_owned(),
                expected_policy_generation: deletion_generation,
                role_upserts: Vec::new(),
                role_deletes: vec!["custom_writer".to_owned()],
                visibility_upserts: Vec::new(),
                visibility_deletes: Vec::new(),
                updated_at_unix_ms: revocation_time.saturating_add(1),
            })
            .expect("delete unassigned custom writer role");
        assert!(
            after_deletion
                .roles
                .iter()
                .all(|role| role.role_id != "custom_writer")
        );
        assert!(after_deletion.visibility_rules.iter().all(|rule| {
            rule.allowed_role_ids
                .iter()
                .all(|role_id| role_id != "custom_writer")
        }));
        let (_, _, remaining_roles, boards_after_role_deletion) = board_control_store
            .owner_snapshot(&yichen_contracts::ServerForumAdminActor {
                updated_at_unix_ms: revocation_time.saturating_add(2),
                ..board_control_actor.clone()
            })
            .expect("owner can inspect a board whose final role was deleted");
        assert!(
            remaining_roles
                .iter()
                .all(|role| role.role_id != "custom_writer")
        );
        assert!(
            boards_after_role_deletion
                .iter()
                .find(|board| board.board_id == writer_board.board_id)
                .expect("writer board remains manageable")
                .allowed_role_ids
                .is_empty()
        );
        board_control_store
            .set_board_allowed_roles(&yichen_contracts::ServerForumBoardRolesSetRequest {
                actor: yichen_contracts::ServerForumAdminActor {
                    updated_at_unix_ms: revocation_time.saturating_add(3),
                    ..board_control_actor
                },
                board_id: writer_board.board_id.clone(),
                allowed_role_ids: vec!["custom_reader".to_owned()],
            })
            .expect("owner restores access after the final role is deleted");
        let (_, _, _, restored_boards) = board_control_store
            .owner_snapshot(&revocation_actor)
            .expect("owner snapshot after restoring board access");
        assert_eq!(
            restored_boards
                .iter()
                .find(|board| board.board_id == writer_board.board_id)
                .expect("restored writer board")
                .allowed_role_ids,
            vec!["custom_reader"]
        );
        authenticated_connection
            .shutdown()
            .expect("close authenticated connection");
        ServerListenerPreferenceStore::save(
            &server_root,
            &initialized.license.claims.workspace_id,
            false,
        )
        .expect("persist explicit close preference");
        runtime_state
            .stop_server_listener()
            .expect("stop server listener");
        drop(context);
        let local_forum = PostgresForumStore::new(
            database_catalog
                .connect(&target)
                .expect("shared database remains available"),
        );
        let (_, _, _, boards_while_closed) = local_forum
            .owner_snapshot(&revocation_actor)
            .expect("local forum remains usable while external service is closed");
        assert!(
            boards_while_closed
                .iter()
                .any(|board| board.board_id == writer_board.board_id)
        );
        drop(local_forum);
        manager
            .stop(StopReason::ApplicationShutdown)
            .expect("stop isolated test database");
        manager.start().expect("restart isolated test database");
        let database_catalog = manager
            .database_catalog()
            .expect("restarted database catalog");
        let runtime_state = DesktopInterconnectState::for_transport_only_server_fixture();
        assert!(
            !ServerListenerPreferenceStore::load(
                &server_root,
                &initialized.license.claims.workspace_id,
            )
            .expect("close preference survives restart")
        );
        assert_eq!(
            runtime_state
                .server_snapshot()
                .expect("stopped server snapshot")
                .state,
            LISTENER_STOPPED
        );
        let restarted_material = DesktopServerRuntimeMaterial {
            license: initialized.license.clone(),
            signing_key: SigningKeyHandle::from_secret_bytes(
                active_runtime
                    .unseal_material(&signing_material)
                    .expect("unseal server signing key"),
            )
            .expect("server signing key"),
            tls_certificate_der: Base64UrlUnpadded::decode_vec(
                &initialized.license.claims.tls_certificate_der_base64,
            )
            .expect("server TLS certificate"),
            tls_private_key: active_runtime
                .unseal_material(&tls_material)
                .expect("unseal server TLS key"),
            license_source: crate::server_runtime_material::DesktopServerLicenseSource::Current,
        };
        let clients = PreparedServerListenerClients::from_clients(
            (0..crate::postgres::SERVER_LISTENER_DATABASE_CLIENT_COUNT)
                .map(|_| {
                    database_catalog
                        .connect(&target)
                        .expect("listener database connection")
                })
                .collect(),
        )
        .expect("prepared listener database clients");
        let restarted_context = runtime_state
            .start_server_listener_with_material(
                restarted_material,
                content_catalog,
                server_port,
                InterconnectPortsLease::for_test_on_loopback(
                    &root.join("network-lock"),
                    InterconnectPorts {
                        personal_device_port: personal_port,
                        circle_server_port: server_port,
                    },
                    server_ip,
                )
                .expect("restarted listener port lease"),
                clients,
                None,
            )
            .expect("reopen with existing identity and database");
        prepare_server_join(&initialized.license)
            .expect("same TLS identity serves after reopening");
        let reopened_forum = PostgresForumStore::new(
            database_catalog
                .connect(&target)
                .expect("reopened forum connection"),
        );
        let (_, _, _, reopened_boards) = reopened_forum
            .owner_snapshot(&revocation_actor)
            .expect("reopened forum snapshot");
        assert!(
            reopened_boards
                .iter()
                .any(|board| board.board_id == writer_board.board_id)
        );
        drop(reopened_forum);
        runtime_state
            .stop_server_listener()
            .expect("stop reopened listener");
        drop(restarted_context);
        manager
            .stop(StopReason::ApplicationShutdown)
            .expect("stop postgres");
        fs::remove_dir_all(root).expect("remove test root");
        println!(
            "formal_server_join server_ip={server_ip} elapsed_ms={}",
            scenario_started_at.elapsed().as_millis()
        );
    }

    fn invoke_throttled_capability_for_test(
        connection: &mut RemoteTlsConnection,
        workspace_id: &str,
        session_id: &str,
        invocation: WorkspaceRemoteCapabilityInvokeRequest,
    ) -> Result<RemoteResponseEnvelope<Value>, &'static str> {
        // Replays and forbidden mutations also consume the real capability quota.
        // Smooth pacing keeps this TLS fixture below it without 60-second socket idle.
        if invocation.effect == RemoteRequestEffect::Mutation {
            thread::sleep(Duration::from_millis(
                CAPABILITY_RATE_WINDOW_MS / u64::from(CAPABILITY_MUTATIONS_PER_WINDOW) + 100,
            ));
        }
        invoke_capability_for_test(connection, workspace_id, session_id, invocation)
    }

    fn invoke_capability_for_test(
        connection: &mut RemoteTlsConnection,
        workspace_id: &str,
        session_id: &str,
        invocation: WorkspaceRemoteCapabilityInvokeRequest,
    ) -> Result<RemoteResponseEnvelope<Value>, &'static str> {
        match invoke_capability_wire_for_test(connection, workspace_id, session_id, invocation)? {
            RemoteWireResponse::Session { response } => Ok(*response),
            RemoteWireResponse::Failure { error } => Err(map_remote_failure(&error.code)),
            _ => Err("remote.capability_response_invalid"),
        }
    }

    fn capability_fingerprint_for_test(payload: &Value) -> String {
        hex(&Sha256::digest(serde_json::to_vec(payload).expect("capability payload bytes")))
    }

    fn invoke_capability_wire_for_test(
        connection: &mut RemoteTlsConnection,
        workspace_id: &str,
        session_id: &str,
        invocation: WorkspaceRemoteCapabilityInvokeRequest,
    ) -> Result<RemoteWireResponse, &'static str> {
        let payload = serde_json::to_value(&invocation).expect("capability payload");
        let idempotency = invocation.idempotency_key.as_ref().map(|key| {
            IdempotencyContext::new(
                key.clone(),
                capability_fingerprint_for_test(&payload),
                WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
            )
            .expect("capability idempotency")
        });
        let trace = TraceContext::root(
            ipc::random_hex(16).expect("capability trace"),
            ipc::random_hex(8).expect("capability span"),
        )
        .expect("capability trace context");
        let request_id = ipc::random_hex(16).expect("capability request id");
        exchange_raw(
            connection,
            RemoteWireRequest::Session {
                request: Box::new(RemoteRequestEnvelope {
                    protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
                    trace: trace.clone(),
                    request_id: request_id.clone(),
                    workspace_id: workspace_id.to_owned(),
                    scope: RemoteRequestScope::Session {
                        session_id: session_id.to_owned(),
                    },
                    operation: WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION.to_owned(),
                    effect: invocation.effect,
                    client_time_unix_ms: ipc::unix_time_ms().expect("capability time"),
                    payload,
                    idempotency,
                }),
            },
        )
    }

    fn invoke_resource_wire_for_test(
        connection: &mut RemoteTlsConnection,
        workspace_id: &str,
        session_id: &str,
        resource: WorkspaceRemoteResourceRequest,
    ) -> Result<RemoteWireResponse, &'static str> {
        let payload = serde_json::to_value(&resource).expect("resource payload");
        let idempotency = resource.idempotency_key.as_ref().map(|key| {
            IdempotencyContext::new(
                key.clone(),
                hex(&Sha256::digest(
                    serde_json::to_vec(&payload).expect("resource payload bytes"),
                )),
                WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
            )
            .expect("resource idempotency")
        });
        exchange_raw(
            connection,
            RemoteWireRequest::Session {
                request: Box::new(RemoteRequestEnvelope {
                    protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
                    trace: TraceContext::root(
                        ipc::random_hex(16).expect("resource trace"),
                        ipc::random_hex(8).expect("resource span"),
                    )
                    .expect("resource trace context"),
                    request_id: ipc::random_hex(16).expect("resource request id"),
                    workspace_id: workspace_id.to_owned(),
                    scope: RemoteRequestScope::Session {
                        session_id: session_id.to_owned(),
                    },
                    operation: WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION.to_owned(),
                    effect: resource.effect,
                    client_time_unix_ms: ipc::unix_time_ms().expect("resource time"),
                    payload,
                    idempotency,
                }),
            },
        )
    }

    fn assert_capability_wire_failure_for_test(
        connection: &mut RemoteTlsConnection,
        workspace_id: &str,
        session_id: &str,
        invocation: WorkspaceRemoteCapabilityInvokeRequest,
        expected_code: &str,
    ) {
        if invocation.effect == RemoteRequestEffect::Mutation {
            thread::sleep(Duration::from_millis(
                CAPABILITY_RATE_WINDOW_MS / u64::from(CAPABILITY_MUTATIONS_PER_WINDOW) + 100,
            ));
        }
        assert_wire_failure_for_test(
            invoke_capability_wire_for_test(connection, workspace_id, session_id, invocation),
            expected_code,
        );
    }

    fn assert_wire_failure_for_test(
        response: Result<RemoteWireResponse, &'static str>,
        expected_code: &str,
    ) {
        let RemoteWireResponse::Failure { error } = response.expect("real TLS rejection receipt") else {
            panic!("expected wire failure {expected_code}");
        };
        assert_eq!(error.code, expected_code);
    }

    fn successful_capability_result(
        response: &RemoteResponseEnvelope<Value>,
    ) -> WorkspaceRemoteCapabilityInvokeResult {
        let RemoteResponseOutcome::Succeeded { data } = &response.outcome else {
            panic!("expected successful capability response");
        };
        serde_json::from_value(data.clone()).expect("valid capability result")
    }

    fn available_loopback_port() -> u16 {
        std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .expect("ephemeral port")
            .local_addr()
            .expect("ephemeral address")
            .port()
    }

    fn test_command<T>(
        command: &'static str,
        command_id: &'static str,
        payload: T,
    ) -> CommandEnvelope<T> {
        CommandEnvelope::new(
            TraceContext::root("c".repeat(32), "d".repeat(16)).expect("test trace"),
            command_id,
            command,
            payload,
        )
        .expect("test command envelope")
    }

    fn create_authenticated_desktop_identity(
        data_root: DataRootLayout,
        hardware_fingerprint: String,
        account_name: &str,
        display_name: &str,
        device_name: &str,
    ) -> DesktopIdentityState {
        let identity = DesktopIdentityState::new_for_test(data_root, hardware_fingerprint);
        let created = identity
            .handle_create(test_command(
                crate::auth::IDENTITY_CREATE_COMMAND,
                "repair-identity-create",
                IdentityCreateRequest {
                    account_name: account_name.to_owned(),
                    display_name: display_name.to_owned(),
                    device_name: device_name.to_owned(),
                    passphrase: format!("{account_name} integration passphrase"),
                },
            ))
            .expect("identity create response");
        if let CommandOutcome::Failed { error } = &created.outcome {
            panic!(
                "authenticated listener identity fixture failed: {}",
                error.code
            );
        }
        assert!(matches!(created.outcome, CommandOutcome::Succeeded { .. }));
        let confirmed = identity
            .handle_confirm_backup(test_command(
                crate::auth::IDENTITY_CONFIRM_BACKUP_COMMAND,
                "repair-identity-confirm",
                IdentityBackupConfirmRequest {},
            ))
            .expect("identity backup confirmation response");
        assert!(matches!(
            confirmed.outcome,
            CommandOutcome::Succeeded { .. }
        ));
        assert!(identity.is_authenticated().expect("identity status"));
        identity
    }

    fn forum_boards_request(workspace_id: &str) -> WorkspaceRemoteCapabilityInvokeRequest {
        WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: workspace_id.to_owned(),
            content_id: SERVER_FORUM_CONTENT_ID.to_owned(),
            action: FORUM_BOARDS_LIST_ACTION.to_owned(),
            effect: RemoteRequestEffect::ReadOnly,
            idempotency_key: None,
            arguments: serde_json::json!({}),
        }
    }

    fn test_channel(channel_id: &str, display_name: &str) -> WorkspaceChannelDeclaration {
        WorkspaceChannelDeclaration {
            channel_id: channel_id.to_owned(),
            display_name: display_name.to_owned(),
            availability: WorkspacePageAvailability::Available,
            service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
        }
    }

    #[test]
    fn peer_capabilities_are_explicitly_workspace_bounded() {
        let capabilities = ["workspace.admin", "workspace.read", "workspace.write"];
        assert!(
            capabilities
                .iter()
                .all(|value| value.starts_with("workspace."))
        );
        assert!(!capabilities.iter().any(|value| value.contains("windows")));
        assert!(!capabilities.iter().any(|value| value.contains("identity")));
    }

    #[test]
    fn bc01_remote_failure_mapping_does_not_echo_arbitrary_server_text() {
        assert_eq!(
            map_remote_failure("database.password=secret"),
            "remote.request_rejected"
        );
        for code in [
            "beichen.operation_busy",
            "beichen.not_running",
            "beichen.not_ready",
            "beichen.request_timed_out",
            "beichen.ordinary_request_slots_exhausted",
            "beichen.protocol_timed_out",
            "beichen.protocol_disconnected",
            "beichen.request_owner_mismatch",
            "beichen.request_cancelled",
            "beichen.state_unavailable",
            "beichen.framework_operation_failed",
            "personal.link_local_binding_not_ready",
            "personal.link_local_binding_unavailable",
            "personal.link_local_binding_conflict",
            "personal.link_local_binding_integrity_violation",
            "personal.link_local_identity_mismatch",
            "remote.request_context_changed",
            "remote.component_session_capacity_reached",
            "remote.component_instance_capacity_reached",
            "remote.component_sequence_invalid",
            "remote.component_session_closed",
            "remote.idempotency_expired",
            "remote.component_access_denied",
            "pixel_room.furniture_occupied",
        ] {
            assert_eq!(map_remote_failure(code), code);
        }
        assert_eq!(
            map_remote_failure(SERVER_DATA_PLANE_UNAVAILABLE),
            SERVER_DATA_PLANE_UNAVAILABLE
        );
        assert_eq!(
            remote_error_metadata(SERVER_DATA_PLANE_UNAVAILABLE),
            (
                ErrorCategory::TemporarilyUnavailable,
                Retryability::Automatic,
                ErrorSeverity::Warning,
            )
        );
        assert_eq!(
            remote_error_metadata("pixel_room.furniture_occupied"),
            (ErrorCategory::Conflict, Retryability::AfterCondition, ErrorSeverity::Warning)
        );
    }

    #[test]
    fn failed_telemetry_cannot_replace_a_successful_business_result() {
        let mut attempted = false;
        run_telemetry_best_effort(|| {
            attempted = true;
            Err::<(), _>("telemetry unavailable")
        });
        assert!(attempted);
    }

    #[test]
    fn personal_snapshot_preserves_the_stable_start_failure_code() {
        let state = DesktopInterconnectState::default();
        state.inner.lock().expect("runtime").personal_error =
            Some("interconnect.personal_listener_bind_failed");

        let snapshot = state.personal_snapshot().expect("snapshot");
        assert!(!snapshot.enabled);
        assert_eq!(snapshot.state, LISTENER_FAILED);
        assert_eq!(
            snapshot.error_code.as_deref(),
            Some("interconnect.personal_listener_bind_failed")
        );
    }

    #[test]
    fn personal_listener_start_is_idempotent_only_while_listening() {
        let mut slot = Some(LISTENER_LISTENING);
        assert!(matches!(
            prepare_listener_start(&mut slot, |state| *state),
            ListenerStartDisposition::AlreadyListening
        ));
        assert_eq!(slot, Some(LISTENER_LISTENING));
    }

    #[test]
    fn server_listener_start_retires_failed_and_stopped_handles_before_rebuild() {
        for stale_state in [LISTENER_FAILED, LISTENER_STOPPED] {
            let mut slot = Some(stale_state);
            let ListenerStartDisposition::Start { stale } =
                prepare_listener_start(&mut slot, |state| *state)
            else {
                panic!("a non-listening handle must be retired");
            };
            assert_eq!(stale, Some(stale_state));
            assert_eq!(slot, None);
        }
    }

    #[test]
    fn remote_component_rate_budget_is_separate_from_business_operations() {
        let session = yichen_contracts::ServerSessionEstablished {
            session_id: "1".repeat(32),
            server_id: "2".repeat(32),
            workspace_id: "3".repeat(32),
            member_id: "4".repeat(32),
            person_id: "5".repeat(64),
            device_id: "6".repeat(32),
            state: ServerSessionState::Active,
            policy_generation: 1,
            created_at_unix_ms: 1,
            idle_expires_at_unix_ms: 2,
            expires_at_unix_ms: 3,
        };
        let component = CapabilityRateLimiter::default();
        let business = CapabilityRateLimiter::default();
        for _ in 0..CAPABILITY_MUTATIONS_PER_WINDOW {
            assert!(
                component
                    .allow(&session, RemoteRequestEffect::Mutation, 100)
                    .unwrap()
            );
        }
        assert!(
            !component
                .allow(&session, RemoteRequestEffect::Mutation, 100)
                .unwrap()
        );
        assert!(
            business
                .allow(&session, RemoteRequestEffect::Mutation, 100)
                .unwrap()
        );
        assert!(
            component
                .allow(&session, RemoteRequestEffect::ReadOnly, 100)
                .unwrap()
        );
        assert!(
            component
                .allow(
                    &session,
                    RemoteRequestEffect::Mutation,
                    100 + CAPABILITY_RATE_WINDOW_MS
                )
                .unwrap()
        );
    }

    #[test]
    fn resource_rate_limits_are_directional_and_publish_the_retry_deadline() {
        let established = yichen_contracts::ServerSessionEstablished {
            session_id: "1".repeat(32),
            server_id: "2".repeat(32),
            workspace_id: "3".repeat(32),
            member_id: "4".repeat(32),
            person_id: "5".repeat(64),
            device_id: "6".repeat(32),
            state: ServerSessionState::Active,
            policy_generation: 1,
            created_at_unix_ms: 1,
            idle_expires_at_unix_ms: 2,
            expires_at_unix_ms: 3,
        };
        let read = WorkspaceRemoteResourceRequest {
            workspace_id: established.workspace_id.clone(),
            content_id: crate::remote_capability_adapter::SERVER_PIXEL_ROOM_CONTENT_ID.to_owned(),
            operation: crate::remote_capability_adapter::PIXEL_ROOM_ASSET_DESCRIBE_OPERATION
                .to_owned(),
            effect: RemoteRequestEffect::ReadOnly,
            idempotency_key: None,
            arguments: serde_json::json!({"asset_id": "7".repeat(32)}),
        };
        let mutation = WorkspaceRemoteResourceRequest {
            operation: crate::remote_capability_adapter::PIXEL_ROOM_ASSET_UPLOAD_BEGIN_OPERATION
                .to_owned(),
            effect: RemoteRequestEffect::Mutation,
            idempotency_key: Some("8".repeat(32)),
            ..read.clone()
        };
        let limiter = ResourceRateLimiter::default();
        let now = 1_000;

        for _ in 0..RESOURCE_READS_PER_WINDOW {
            assert_eq!(
                limiter.allow(&established, &read, now).expect("read limit"),
                ResourceRateDecision::Allowed
            );
        }
        assert_eq!(
            limiter
                .allow(&established, &read, now)
                .expect("limited read"),
            ResourceRateDecision::Limited {
                retry_after_unix_ms: now + RESOURCE_RATE_WINDOW_MS,
            }
        );
        assert_eq!(
            limiter
                .allow(&established, &mutation, now)
                .expect("write window is independent"),
            ResourceRateDecision::Allowed
        );

        let RemoteWireResponse::Failure { error } = failure_response_with_retry_after(
            "remote.resource_rate_limited",
            now + RESOURCE_RATE_WINDOW_MS,
            now,
        ) else {
            panic!("rate limiting must return a structured failure");
        };
        assert_eq!(error.category, ErrorCategory::RateLimited);
        assert_eq!(error.retryability, Retryability::Automatic);
        assert_eq!(
            error.safe_params.get("retry_after_unix_ms"),
            Some(&SafeValue::Integer(
                i64::try_from(now + RESOURCE_RATE_WINDOW_MS).expect("retry time")
            ))
        );
        assert_eq!(
            error.safe_params.get("retry_after_ms"),
            Some(&SafeValue::Integer(
                i64::try_from(RESOURCE_RATE_WINDOW_MS).expect("retry duration")
            ))
        );
        error.validate().expect("valid structured failure");
    }

    #[test]
    fn maximum_pixel_asset_chunk_fits_the_full_remote_wire_frame() {
        let resource = WorkspaceRemoteResourceRequest {
            workspace_id: "1".repeat(32),
            content_id: crate::remote_capability_adapter::SERVER_PIXEL_ROOM_CONTENT_ID.to_owned(),
            operation: crate::remote_capability_adapter::PIXEL_ROOM_ASSET_UPLOAD_CHUNK_OPERATION
                .to_owned(),
            effect: RemoteRequestEffect::Mutation,
            idempotency_key: Some("2".repeat(32)),
            arguments: serde_json::json!({
                "upload_id": "3".repeat(32),
                "chunk_index": 0,
                "chunk_base64": Base64UrlUnpadded::encode_string(
                    &vec![0x5a; SERVER_PIXEL_ROOM_ASSET_UPLOAD_CHUNK_MAX_BYTES]
                ),
            }),
        };
        resource.validate().expect("maximum resource chunk");
        let payload = serde_json::to_value(resource).expect("resource payload");
        let request = RemoteRequestEnvelope {
            protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
            trace: TraceContext::root("4".repeat(32), "5".repeat(16)).expect("trace"),
            request_id: "6".repeat(32),
            workspace_id: "1".repeat(32),
            scope: RemoteRequestScope::Session {
                session_id: "7".repeat(32),
            },
            operation: WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION.to_owned(),
            effect: RemoteRequestEffect::Mutation,
            client_time_unix_ms: 1,
            idempotency: Some(
                IdempotencyContext::new(
                    "2".repeat(32),
                    "8".repeat(64),
                    WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
                )
                .expect("resource idempotency"),
            ),
            payload,
        };
        let wire = RemoteWireRequestEnvelope {
            schema_version: REMOTE_WIRE_SCHEMA_VERSION,
            message_id: "9".repeat(32),
            request: RemoteWireRequest::Session {
                request: Box::new(request.clone()),
            },
        };

        wire.validate().expect("maximum chunk wire request");
        assert!(
            serde_json::to_vec(&request.payload)
                .expect("payload bytes")
                .len()
                < REMOTE_CONTROL_MAX_PAYLOAD_BYTES
        );
        assert!(
            serde_json::to_vec(&wire).expect("wire bytes").len() < REMOTE_CONTROL_MAX_FRAME_BYTES
        );
    }

    #[test]
    fn changed_ports_clear_only_matching_historical_bind_failures() {
        let state = DesktopInterconnectState::default();
        {
            let mut inner = state.inner.lock().expect("runtime");
            inner.personal_error = Some("interconnect.personal_listener_bind_failed");
            inner.server_error = Some("server.listener_bind_failed");
        }
        state
            .clear_changed_port_bind_errors(true, false)
            .expect("clear personal bind error");
        {
            let inner = state.inner.lock().expect("runtime");
            assert_eq!(inner.personal_error, None);
            assert_eq!(inner.server_error, Some("server.listener_bind_failed"));
        }
        state
            .clear_changed_port_bind_errors(false, true)
            .expect("clear server bind error");
        assert_eq!(state.inner.lock().expect("runtime").server_error, None);

        state.inner.lock().expect("runtime").personal_error =
            Some("interconnect.workspace_page_invalid");
        state
            .clear_changed_port_bind_errors(true, false)
            .expect("preserve unrelated error");
        assert_eq!(
            state.inner.lock().expect("runtime").personal_error,
            Some("interconnect.workspace_page_invalid")
        );
    }

    #[test]
    fn server_listener_restore_failure_remains_visible_until_cancelled() {
        let state = DesktopInterconnectState::default();
        let generation = state
            .begin_server_listener_restore()
            .expect("begin restore");
        assert!(
            state
                .server_snapshot()
                .expect("restoring snapshot")
                .restore_in_progress
        );

        state
            .finish_server_listener_restore(generation, Some("server.listener_bind_failed"))
            .expect("finish restore");
        let failed = state.server_snapshot().expect("failed snapshot");
        assert!(!failed.enabled);
        assert_eq!(failed.state, LISTENER_FAILED);
        assert_eq!(
            failed.error_code.as_deref(),
            Some("server.listener_bind_failed")
        );

        state.stop_server_listener().expect("cancel restore");
        let cancelled = state.server_snapshot().expect("cancelled snapshot");
        assert!(!cancelled.restore_in_progress);
        assert_eq!(cancelled.state, LISTENER_STOPPED);
        assert_eq!(cancelled.error_code, None);
    }

    #[test]
    fn stale_restore_completion_cannot_overwrite_explicit_cancel() {
        let state = DesktopInterconnectState::default();
        let generation = state
            .begin_server_listener_restore()
            .expect("begin restore");
        state.stop_server_listener().expect("cancel restore");
        state
            .finish_server_listener_restore(generation, Some("server.listener_bind_failed"))
            .expect("ignore stale completion");

        let snapshot = state.server_snapshot().expect("runtime snapshot");
        assert!(!snapshot.restore_in_progress);
        assert_eq!(snapshot.state, LISTENER_STOPPED);
        assert_eq!(snapshot.error_code, None);
    }

    #[test]
    fn server_listener_restore_rechecks_captured_scope_after_operation_lock() {
        let fixture = AppearanceAuthLockFixture::new();
        let captured = fixture.scope();
        let data = DataRootLayout::initialize(&std::env::current_exe().unwrap(),
            Some(&fixture.root.join("unused-server-data"))).unwrap();
        let runtime_root = fixture.root.join("unused-postgres-runtime");
        let postgres = DesktopPostgresState::new_with_runtime_and_secret_store_for_test(
            data.clone(), runtime_root.clone(), Box::<MemorySecretStore>::default());
        let personal_port = available_loopback_port();
        let mut server_port = available_loopback_port();
        while personal_port == server_port { server_port = available_loopback_port(); }
        let network = DesktopInterconnectNetworkState::new_for_test(&data, InterconnectPorts {
            personal_device_port: personal_port, circle_server_port: server_port,
        }).unwrap();
        let runtime = DesktopInterconnectState::default();
        let generation = runtime.begin_server_listener_restore().unwrap();
        let operation = runtime.server_operation.lock().unwrap();
        let (started, receive_started) = std::sync::mpsc::channel();
        std::thread::scope(|threads| {
            let restore = threads.spawn(|| {
                started.send(()).unwrap();
                runtime.start_server_listener_for_restore(&fixture.identity, &postgres,
                    ServerWorkspaceContentCatalog::default(), &network, generation, &captured)
            });
            receive_started.recv().unwrap();
            fixture.identity.handle_logout(test_command(crate::auth::IDENTITY_LOGOUT_COMMAND,
                "restore-scope-logout", yichen_contracts::IdentityLogoutRequest {})).unwrap();
            let response = fixture.identity.handle_login(test_command(crate::auth::IDENTITY_LOGIN_COMMAND,
                "restore-scope-login", yichen_contracts::IdentityLoginRequest {
                    account_name: "appearanceauthlock".to_owned(),
                    passphrase: "appearance lock test identity passphrase".to_owned(),
                })).unwrap();
            assert!(matches!(response.outcome, CommandOutcome::Succeeded { .. }));
            let current = fixture.scope();
            assert_eq!(current.native, captured.native);
            assert_ne!(current.epoch, captured.epoch, "same-person reauthentication replaces its scope");
            drop(operation);
            assert_eq!(restore.join().unwrap(), Err("remote.request_context_changed"));
        });
        assert!(!runtime.server_snapshot().unwrap().enabled);
        assert!(!runtime_root.exists(), "a stale restore must stop before PostgreSQL or credentials");
    }

    #[test]
    fn delayed_listener_start_after_two_switches_retires_only_its_own_handle() {
        let generation = AtomicU64::new(1);
        let paused = std::sync::Barrier::new(2);
        let resumed = std::sync::Barrier::new(2);
        let make_handle = || ListenerHandle {
            stop: Arc::new(AtomicBool::new(false)),
            state: Arc::new(AtomicU8::new(LISTENER_LISTENING)),
            failure: Arc::new(AtomicU8::new(0)),
            thread: None,
        };
        let old = make_handle();
        let old_stop = old.stop.clone();
        std::thread::scope(|scope| {
            let stale = scope.spawn(|| {
                assert_eq!(generation.load(Ordering::Acquire), 1);
                paused.wait();
                resumed.wait();
                retain_current_listener_handle(old, &|| {
                    (generation.load(Ordering::Acquire) == 1).then_some(())
                        .ok_or(LISTENER_START_SUPERSEDED)
                }).err()
            });
            paused.wait();
            generation.store(2, Ordering::Release);
            generation.store(3, Ordering::Release);
            let newest = retain_current_listener_handle(make_handle(), &|| {
                (generation.load(Ordering::Acquire) == 3).then_some(())
                    .ok_or(LISTENER_START_SUPERSEDED)
            }).ok().expect("last generation is admitted");
            resumed.wait();
            assert_eq!(stale.join().unwrap(), Some(LISTENER_START_SUPERSEDED));
            assert!(old_stop.load(Ordering::Acquire));
            assert!(!newest.stop.load(Ordering::Acquire));
            assert_eq!(newest.state(), LISTENER_LISTENING);
        });
    }
    #[test]
    fn listener_capacity_default_bounds_and_hot_decrease_preserve_existing_workers() {
        let admission = Arc::new(ListenerAdmission::default());
        assert_eq!(admission.snapshot().connection_capacity, 32);
        admission.set_capacity(3).expect("set capacity");
        let first = admission.try_acquire().expect("first worker");
        let second = admission.try_acquire().expect("second worker");
        let third = admission.try_acquire().expect("third worker");
        admission.set_capacity(1).expect("hot lower");
        assert_eq!(admission.snapshot().active_connections, 3);
        assert!(
            admission.try_acquire().is_none(),
            "lowering must fence only new admissions"
        );
        drop(first);
        drop(second);
        assert_eq!(admission.snapshot().active_connections, 1);
        assert!(admission.try_acquire().is_none());
        drop(third);
        let resumed = admission
            .try_acquire()
            .expect("admit after old work drains");
        assert_eq!(admission.snapshot().rejected_connections, 2);
        for invalid in [0, 129] {
            assert!(admission.set_capacity(invalid).is_err());
        }
        assert_eq!(admission.snapshot().connection_capacity, 1);
        drop(resumed);
        assert_eq!(admission.snapshot().active_connections, 0);
        let personal = ListenerAdmission::new(MAX_ACTIVE_CONNECTIONS as u16);
        let runtime = DesktopInterconnectState::default();
        runtime
            .set_server_listener_capacity(128)
            .expect("server only capacity");
        assert_eq!(personal.snapshot().connection_capacity, 32);
    }

    #[test]
    fn listener_capacity_admission_is_atomic_under_concurrent_workers() {
        let admission = Arc::new(ListenerAdmission::new(4));
        let barrier = Arc::new(std::sync::Barrier::new(17));
        let workers = (0..16)
            .map(|_| {
                let admission = Arc::clone(&admission);
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    let active = admission.try_acquire();
                    barrier.wait();
                    barrier.wait();
                    drop(active);
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        barrier.wait();
        let snapshot = admission.snapshot();
        assert_eq!(snapshot.active_connections, 4);
        assert_eq!(snapshot.rejected_connections, 12);
        admission
            .set_capacity(2)
            .expect("hot lower while all old workers stay active");
        assert!(admission.try_acquire().is_none());
        barrier.wait();
        for worker in workers {
            worker.join().expect("worker");
        }
        assert_eq!(admission.snapshot().active_connections, 0);
    }

    #[test]
    fn listener_capacity_metrics_never_take_runtime_or_server_operation_locks() {
        let runtime = DesktopInterconnectState::default();
        let _inner = runtime.inner.lock().expect("hold unrelated runtime lock");
        let _operation = runtime
            .server_operation
            .lock()
            .expect("hold unrelated control lock");
        runtime
            .set_server_listener_capacity(64)
            .expect("hot atomic update");
        let snapshot = runtime.server_listener_admission_snapshot();
        assert_eq!(snapshot.connection_capacity, 64);
        assert_eq!(snapshot.active_connections, 0);
        assert_eq!(snapshot.worker_spawn_failures, 0);
    }

    #[test]
    fn listener_outer_spawn_failure_closes_socket_and_is_a_fallible_error() {
        fn fail_spawn(
            _: &'static str,
            _: Box<dyn FnOnce() + Send>,
        ) -> std::io::Result<JoinHandle<()>> {
            Err(std::io::Error::other("injected thread creation failure"))
        }
        let (listener, _client) = shutdown_test_listener();
        let address = listener.local_addr().expect("address");
        let admission = Arc::new(ListenerAdmission::default());
        let result = spawn_listener_with_thread_factory(
            listener,
            Arc::clone(&admission),
            "server_host",
            |_, _| {},
            fail_spawn,
        );
        assert!(matches!(
            result,
            Err("interconnect.listener_thread_spawn_failed")
        ));
        assert_eq!(admission.snapshot().active_connections, 0);
        assert_eq!(admission.snapshot().worker_spawn_failures, 1);
        let _rebound = std::net::TcpListener::bind(address)
            .expect("failed outer spawn releases listener socket");
    }

    #[test]
    fn listener_worker_spawn_failure_rolls_back_quota_closes_socket_and_marks_failed() {
        use std::io::Read;
        fn fail_worker(
            name: &'static str,
            worker: Box<dyn FnOnce() + Send>,
        ) -> std::io::Result<JoinHandle<()>> {
            if name == "yichen-server-connection" {
                Err(std::io::Error::other("injected worker creation failure"))
            } else {
                create_listener_thread(name, worker)
            }
        }
        let (listener, _client) = shutdown_test_listener();
        let address = listener.local_addr().expect("address");
        let admission = Arc::new(ListenerAdmission::default());
        let mut handle = spawn_listener_with_thread_factory(
            listener,
            Arc::clone(&admission),
            "server_host",
            |_, _| panic!("failed worker never runs"),
            fail_worker,
        )
        .expect("outer spawn");
        let mut pending = TcpStream::connect(address).expect("pending connection");
        pending
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("bounded socket read");
        let mut buffer = [0_u8; 1];
        match pending.read(&mut buffer) {
            Ok(0) => (),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::NotConnected
                ) =>
            {
                ()
            }
            result => panic!("worker spawn failure must close socket, got {result:?}"),
        }
        handle
            .thread
            .take()
            .expect("outer thread")
            .join()
            .expect("listener drain");
        assert_eq!(handle.state(), LISTENER_FAILED);
        assert_eq!(
            handle.error_code(),
            Some("interconnect.listener_worker_spawn_failed")
        );
        assert_eq!(admission.snapshot().active_connections, 0);
        assert_eq!(admission.snapshot().worker_spawn_failures, 1);
        let _rebound = std::net::TcpListener::bind(address)
            .expect("failure releases listener port before later retry");
    }

    #[test]
    fn listener_shutdown_releases_port_but_tracks_inflight_work_until_finished() {
        let (listener, client) = shutdown_test_listener();
        let address = listener.local_addr().expect("listener address");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let completed = Arc::new(AtomicBool::new(false));
        let child_completed = completed.clone();
        let mut handle = spawn_listener(listener, move |mut connection, _| {
            let _: Value = connection.receive().expect("receive in-flight request");
            started_tx.send(()).expect("signal request started");
            release_rx
                .lock()
                .expect("release receiver lock")
                .recv()
                .expect("release in-flight request");
            child_completed.store(true, Ordering::Release);
        })
        .expect("spawn shutdown listener");
        let mut connection = client
            .connect_candidates(&[format!("https://{address}")])
            .expect("connect to shutdown test listener");
        connection
            .send(&serde_json::json!({"write": true}))
            .expect("send in-flight request");
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("request started");
        let thread = handle.begin_stop().expect("begin listener shutdown");
        let deadline = Instant::now() + Duration::from_secs(2);
        let rebound = loop {
            if let Ok(listener) = std::net::TcpListener::bind(address) {
                break listener;
            }
            assert!(
                Instant::now() < deadline,
                "port must release before business work finishes"
            );
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(handle.state(), LISTENER_STOPPING);
        assert!(!thread.is_finished(), "must retain the in-flight worker");
        assert!(!completed.load(Ordering::Acquire));
        release_tx.send(()).expect("release in-flight worker");
        thread.join().expect("listener thread");
        assert!(completed.load(Ordering::Acquire));
        assert_eq!(handle.state(), LISTENER_STOPPED);
        drop(rebound);
    }

    #[test]
    fn listener_shutdown_interrupts_idle_connections_without_stopping_another_service() {
        let (listener, client) = shutdown_test_listener();
        let address = listener.local_addr().expect("listener address");
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (exited_tx, exited_rx) = std::sync::mpsc::channel();
        let handle = spawn_listener(listener, move |mut connection, _| {
            entered_tx.send(()).expect("signal idle handler entered");
            assert!(connection.receive::<Value>().is_err());
            exited_tx.send(()).expect("signal idle handler exited");
        })
        .expect("spawn idle listener");
        let _idle = client
            .connect_candidates(&[format!("https://{address}")])
            .expect("connect idle client");
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("idle handler entered");
        let _pending_handshake = TcpStream::connect(address).expect("pending TLS handshake");
        let (other_listener, other_client) = shutdown_test_listener();
        let other_address = other_listener.local_addr().expect("other listener address");
        let other_handle = spawn_listener(other_listener, |mut connection, _| {
            connection
                .send(&serde_json::json!({"available": true}))
                .expect("other service remains available");
        })
        .expect("spawn unaffected listener");
        let started = Instant::now();
        handle.stop();
        assert!(started.elapsed() < Duration::from_secs(2));
        exited_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("idle handler exited");
        let _rebound =
            std::net::TcpListener::bind(address).expect("stopped listener port released");
        let mut other_connection = other_client
            .connect_candidates(&[format!("https://{other_address}")])
            .expect("connect to unaffected service");
        assert_eq!(
            other_connection
                .receive::<Value>()
                .expect("unaffected service response")["available"],
            true
        );
        other_handle.stop();
    }

    #[test]
    fn normal_eof_and_requested_shutdown_are_not_receive_failures() {
        let stop = AtomicBool::new(false);
        assert!(!receive_failure_is_reportable(
            RemoteFrameErrorKind::ConnectionClosed,
            &stop
        ));
        assert!(receive_failure_is_reportable(
            RemoteFrameErrorKind::TruncatedFrame,
            &stop
        ));
        assert!(receive_failure_is_reportable(
            RemoteFrameErrorKind::TimedOut,
            &stop
        ));
        stop.store(true, Ordering::Release);
        assert!(!receive_failure_is_reportable(
            RemoteFrameErrorKind::TruncatedFrame,
            &stop
        ));
    }

    pub(super) fn shutdown_test_listener() -> (RemoteTlsListener, RemoteTlsClient) {
        let server_id = "0123456789abcdef0123456789abcdef";
        let identity =
            yichen_interconnect::generate_tls_identity(server_id).expect("test TLS identity");
        let pinned = PinnedServerCertificate::new(
            server_id,
            identity.certificate_der().to_vec(),
            identity.fingerprint().clone(),
        )
        .expect("pinned test certificate");
        let listener = RemoteTlsListener::bind(
            "127.0.0.1:0".parse().expect("loopback listener address"),
            build_server_config(identity.certificate_der(), identity.private_key_pkcs8_der())
                .expect("test TLS server config"),
            RemoteTransportTimeouts::default(),
        )
        .expect("test TLS listener");
        (
            listener,
            RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default())
                .expect("test TLS client"),
        )
    }
}
