use super::*;
use crate::personal_device_trust_runtime::{
    AuthenticatedPersonalAuthority, PersonalPdiHostDecision, PersonalSessionAuthorizationGuard,
    PreparedPersonalSessionAuthorization,
};
use serde::{Deserialize, Serialize};
use yichen_contracts::{
    PDI_CLIENT_CAPABILITIES, PDI_CLIENT_MAX_ONLINE_TTL_MS, PDI_CLIENT_SESSION_ABSOLUTE_MS,
    PDI_CLIENT_SESSION_IDLE_MS, PDI_CLIENT_VERSION, PDI_CLIENT_V3_VERSION, PDI_CLIENT_V3_CAPABILITIES, PdiClientAuthenticationResult,
    PdiClientCompletion, PdiClientPresentation,
    PdiRelayScopeV1, PdiRelayScopesV1, PdiRelayScopesRequestV1, PdiHostSourceRefV1,
    PdiSoftwareSourceRefV1, PdiRelayPullV3, PdiRelayEventSourceRequestV3, PdiRelayAckV3,
    PdiRelayAiPublishV3, PdiRelayAiReceiptRequestV3,
    PdiConnectionKeepaliveRequestV1, PdiConnectionKeepaliveAckV1,
    PdiSourceConnectionObservationV1, PdiSourceConnectionStateV1,
    PDI_AUTHENTICATED_CONTACT_GRACE_MS, PdiPersonalRosterV1, PdiPersonalRosterRequestV1,
    PdiPersonalRosterSourceV1, PdiPersonalRosterAudienceV1, PdiPersonalRosterHistoryCoverageV1,
    PdiPersonalRosterAuthorizationV1,
    PdiRelayScopeStatusSnapshotV1, PdiRelayScopeStatusV1, PdiRelayScopeStateV1, PdiRelayScopeStatusRequestV1,
};
use yichen_server::{
    PersonalConversationAdmission, PersonalConversationAiPublish, PersonalConversationHostBinding,
    PersonalConversationPresentationCapabilitiesV1,
    PersonalConversationPrincipal, PersonalConversationProfilePublish, PersonalConversationPublish,
    PersonalConversationGroupCreate, PersonalConversationGroupDissolve, PersonalConversationGroupAuthority,
    ServerConversationError, ServerConversationErrorKind,
    PdiConversationServerBinding, PdiConversationNativeAuthor,
};
#[path = "interconnect_direct_ai_availability.rs"]
mod direct_ai;
pub(crate) use direct_ai::direct_ai_availability;

#[path = "interconnect_conversation_media.rs"]
pub(crate) mod conversation_media;

#[derive(Default)]
pub(super) struct NativeLocalOwner(Mutex<Option<NativeLocalOwnerCache>>);

/// Publication policy is independent of identity and device trust. Always take
/// this fence before SQL, identity admission, trust and the actual read/effect.
#[derive(Default)]
pub(super) struct ServerPdiProjectionFence(std::sync::RwLock<()>);

impl ServerPdiProjectionFence {
    fn read(&self) -> Result<std::sync::RwLockReadGuard<'_, ()>, &'static str> {
        self.0.read().map_err(|_| "workspace.business_unavailable")
    }

    fn write(&self) -> Result<std::sync::RwLockWriteGuard<'_, ()>, &'static str> {
        self.0.write().map_err(|_| "workspace.business_unavailable")
    }

    #[cfg(test)]
    pub(super) fn write_is_blocked(&self) -> bool {
        matches!(self.0.try_write(), Err(std::sync::TryLockError::WouldBlock))
    }
}

pub(crate) fn enter_server_pdi_projection(runtime: &DesktopInterconnectState)
    -> Result<std::sync::RwLockReadGuard<'_, ()>, &'static str> {
    runtime.server_pdi_projection.read()
}

pub(crate) fn register_native_request(app: &AppHandle) -> Result<impl Drop, &'static str> {
    app.state::<DesktopInterconnectState>().register_owned_source_work()
}

impl DesktopInterconnectState {
    pub(crate) fn source_projection_trust(&self) -> Arc<PersonalDeviceTrustRuntime> {
        Arc::clone(&self.personal_trust)
    }
}

struct NativeLocalOwnerCache {
    epoch: String,
    database_binding: String,
    store: Arc<PostgresConversationStore>,
}

impl NativeLocalOwnerCache {
    fn matches(&self, scope: &AuthenticatedInterconnectScope) -> bool {
        self.epoch == scope.epoch
            && self.database_binding == scope.profile.workspace_database_key()
            && self.store.has_usable_client()
    }
}

pub(crate) struct NativeLocalAdmission<'a> {
    identity: &'a DesktopIdentityState,
    scope: &'a AuthenticatedInterconnectScope,
    principal: &'a PersonalConversationPrincipal,
    stop: &'a AtomicBool,
}

impl PersonalConversationAdmission for NativeLocalAdmission<'_> {
    type Guard<'a> = crate::auth::NativeInterconnectCommitGuard<'a> where Self: 'a;
    fn enter<'a>(&'a self, principal: &PersonalConversationPrincipal) -> Result<Self::Guard<'a>, ServerConversationError> {
        if principal != self.principal || principal.identity_epoch() != self.scope.epoch
            || self.stop.load(Ordering::Acquire) {
            return Err(ServerConversationError::native_admission_rejected());
        }
        self.identity.enter_interconnect_commit(self.scope)
            .map_err(|_| ServerConversationError::native_admission_rejected())
    }
}

/// Local UI and the original framework pump share this same personal owner.
/// No listener, Server member/license, or browser-authored principal is needed.
pub(crate) fn with_native_owner<R>(
    app: &AppHandle, scope: &AuthenticatedInterconnectScope,
    action: impl FnOnce(&PostgresConversationStore, &PersonalConversationPrincipal, &NativeLocalAdmission<'_>)
        -> Result<R, ServerConversationError>,
) -> Result<R, (&'static str, bool)> {
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope).map_err(|code| (code, false))?;
    let runtime = app.state::<DesktopInterconnectState>();
    if runtime.keepalive_stopped.load(Ordering::Acquire) { return Err(("interconnect.runtime_stopped", false)); }
    let host = PersonalConversationHostBinding::from_native_profile(
        scope.native.owner_person_id.clone(), scope.native.device_id.clone(),
        scope.native.personal_workspace_id.clone(), scope.profile.workspace_database_key().to_owned(),
    ).map_err(conversation_failure)?;
    let principal = PersonalConversationPrincipal::from_native_authority(
        host, scope.native.owner_person_id.clone(), scope.native.device_id.clone(),
        scope.native.personal_workspace_id.clone(), scope.native.native_principal_id.clone(),
        scope.epoch.clone(), 1,
    ).map_err(conversation_failure)?;
    let cached = runtime.pdi_local_owner.0.lock().map_err(|_| ("workspace.business_unavailable", false))?
        .as_ref().filter(|cached| cached.matches(scope)).map(|cached| cached.store.clone());
    let store = match cached {
        Some(store) => store,
        None => {
            let client = app.state::<DesktopPostgresState>().connect_local_conversation_owner_for_scope(scope)
                .map_err(|code| (code, false))?;
            let store = Arc::new(PostgresConversationStore::new(client)
                .with_direct_ai_availability(direct_ai_availability(app.clone(),scope.clone())));
            let (selected, retired) = identity.with_current_interconnect_scope(scope, |_| {
                let mut cached = runtime.pdi_local_owner.0.lock().map_err(|_| "workspace.business_unavailable")?;
                if let Some(current) = cached.as_ref().filter(|cached| cached.matches(scope)) {
                    return Ok((current.store.clone(), None));
                }
                let retired = cached.replace(NativeLocalOwnerCache {
                    epoch: scope.epoch.clone(), database_binding: scope.profile.workspace_database_key().to_owned(), store: store.clone(),
                });
                Ok((store.clone(), retired))
            }).map_err(|code| (code, false))?;
            // Closing a replaced PostgreSQL client can block; never do it while
            // holding the identity session mutex or cache publication lock.
            drop(retired);
            selected
        }
    };
    let admission = NativeLocalAdmission { identity: &identity, scope, principal: &principal, stop: &runtime.keepalive_stopped };
    action(&store, &principal, &admission).map_err(conversation_failure)
}

pub(crate) struct NativePdiServerOwner {
    pub(crate) store: Arc<PostgresConversationStore>,
    pub(crate) binding: PdiConversationServerBinding,
}

pub(crate) fn current_server_owner(app:&AppHandle,scope:&AuthenticatedInterconnectScope,prepare_owner:bool) -> Result<Option<NativePdiServerOwner>,&'static str> {
    use crate::server_runtime_material::{DesktopServerRootCondition,DesktopServerRuntimeMaterial};
    let identity=app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope)?;
    let postgres=app.state::<DesktopPostgresState>();
    let inspection=DesktopServerRuntimeMaterial::inspect_root_read_only(&postgres.primary_server_root(),ipc::unix_time_ms()?.max(1))?;
    match inspection.condition {
        DesktopServerRootCondition::Missing => return Ok(None),
        DesktopServerRootCondition::Ready => {},
        _ => return Err("workspace.business_unavailable"),
    }
    let license=inspection.public_material.ok_or("workspace.business_unavailable")?.license;
    let client=if prepare_owner {postgres.connect_primary_server_database_with_license(&identity,&license)?}
        else {postgres.try_connect_primary_server_database_if_running_with_license(&identity,&license)?.ok_or("workspace.business_unavailable")?};
    let server_store=yichen_server::PostgresServerStore::new(client);
    let verified=yichen_server::verify_server_runtime_binding_in_store(&server_store,&license,
        &yichen_server::ServerInitializationRecoveryBinding {owner_person_id:&scope.native.owner_person_id,
            owner_identity_public_key:&scope.identity_public_key,owner_device_id:&scope.native.device_id,
            owner_device_public_key:&scope.device_public_key}).map_err(|_| "workspace.source_mismatch")?;
    let member_client=postgres.try_connect_primary_server_database_if_running_with_license(&identity,&license)?
        .ok_or("workspace.business_unavailable")?;
    let membership=yichen_server::PostgresMembershipStore::new(member_client);
    let creator=crate::server_runtime_binding::capture_local_server_creator(&identity,scope,&membership,&license.claims.workspace_id)?
        .ok_or("workspace.business_unavailable")?;
    let member=membership.read_owner_principal(&verified.owner).map_err(|_| "workspace.business_unavailable")?
        .ok_or("workspace.business_unavailable")?;
    let host=PersonalConversationHostBinding::from_native_profile(scope.native.owner_person_id.clone(),scope.native.device_id.clone(),
        scope.native.personal_workspace_id.clone(),scope.profile.workspace_database_key().to_owned()).map_err(|error| conversation_failure(error).0)?;
    let binding=PdiConversationServerBinding::from_verified_runtime(&verified,&member,host).map_err(|error| conversation_failure(error).0)?;
    if serde_json::to_value(binding.native_origin()).map_err(|_| "workspace.business_unavailable")? != creator.origin(&identity,scope)? {
        return Err("workspace.source_mismatch");
    }
    identity.check_interconnect_scope(scope)?;
    Ok(Some(NativePdiServerOwner {store:Arc::new(PostgresConversationStore::new(server_store.into_client()
        .map_err(|_| "workspace.business_unavailable")?).with_direct_ai_availability(direct_ai_availability(app.clone(),scope.clone()))),binding}))
}

pub(crate) fn native_server_send_provider(app:AppHandle) -> crate::remote_capability_adapter::NativeServerConversationSend {
    Arc::new(move |store,request,idempotency,expires| {
        let _owned=register_native_request(&app).map_err(|_| ServerConversationError::native_admission_rejected())?;
        let identity=app.state::<DesktopIdentityState>();
        let scope=identity.authenticated_interconnect_scope().map_err(|_| ServerConversationError::native_admission_rejected())?
            .ok_or_else(ServerConversationError::native_admission_rejected)?;
        let owner=current_server_owner(&app,&scope,false).map_err(|_| ServerConversationError::native_admission_rejected())?
            .ok_or_else(ServerConversationError::native_admission_rejected)?;
        let host=PersonalConversationHostBinding::from_native_profile(scope.native.owner_person_id.clone(),scope.native.device_id.clone(),
            scope.native.personal_workspace_id.clone(),scope.profile.workspace_database_key().to_owned())?;
        let principal=PersonalConversationPrincipal::from_native_authority(host,scope.native.owner_person_id.clone(),scope.native.device_id.clone(),
            scope.native.personal_workspace_id.clone(),scope.native.native_principal_id.clone(),scope.epoch.clone(),1)?;
        let runtime=app.state::<DesktopInterconnectState>();
        let admission=NativeLocalAdmission {identity:&identity,scope:&scope,principal:&principal,stop:&runtime.keepalive_stopped};
        let author=PdiConversationNativeAuthor::from_native_authority(owner.binding,&principal)?;
        store.send_idempotent_native(request,idempotency,expires,&author,&admission)
    })
}

pub(crate) fn native_server_content_send_provider(app:AppHandle)->crate::remote_capability_adapter::NativeServerConversationContentSend {
    Arc::new(move |store,request,idempotency,expires| {
        let _owned=register_native_request(&app).map_err(|_|ServerConversationError::native_admission_rejected())?;
        let identity=app.state::<DesktopIdentityState>();
        let scope=identity.authenticated_interconnect_scope().map_err(|_|ServerConversationError::native_admission_rejected())?
            .ok_or_else(ServerConversationError::native_admission_rejected)?;
        let owner=current_server_owner(&app,&scope,false).map_err(|_|ServerConversationError::native_admission_rejected())?
            .ok_or_else(ServerConversationError::native_admission_rejected)?;
        let host=PersonalConversationHostBinding::from_native_profile(scope.native.owner_person_id.clone(),scope.native.device_id.clone(),
            scope.native.personal_workspace_id.clone(),scope.profile.workspace_database_key().to_owned())?;
        let principal=PersonalConversationPrincipal::from_native_authority(host,scope.native.owner_person_id.clone(),scope.native.device_id.clone(),
            scope.native.personal_workspace_id.clone(),scope.native.native_principal_id.clone(),scope.epoch.clone(),1)?;
        let runtime=app.state::<DesktopInterconnectState>();
        let admission=NativeLocalAdmission {identity:&identity,scope:&scope,principal:&principal,stop:&runtime.keepalive_stopped};
        let attachments=app.state::<yichen_transfer::ConversationAttachmentStore>();
        let now=ipc::unix_time_ms().map_err(|_|ServerConversationError::native_admission_rejected())?;
        for part in &request.content.parts {
            if let yichen_contracts::ConversationContentPartV1::Attachment {attachment,..}=part {
                let owned=attachments.media_attachment(&scope.native.owner_person_id,&attachment.media_ref,&attachment.metadata,now)
                    .map_err(|_|ServerConversationError::native_admission_rejected())?;
                if owned.display_name!=attachment.display_name {return Err(ServerConversationError::native_admission_rejected());}
            }
        }
        let author=PdiConversationNativeAuthor::from_native_authority(owner.binding,&principal)?;
        store.send_content_idempotent_native(request,idempotency,expires,&author,&admission)
    })
}

pub(crate) fn native_server_file_send_provider(app:AppHandle)->crate::remote_capability_adapter::NativeServerConversationFileSend {
    Arc::new(move |store,request,idempotency,expires| {
        let _owned=register_native_request(&app).map_err(|_|ServerConversationError::native_admission_rejected())?;
        let identity=app.state::<DesktopIdentityState>();
        let scope=identity.authenticated_interconnect_scope().map_err(|_|ServerConversationError::native_admission_rejected())?
            .ok_or_else(ServerConversationError::native_admission_rejected)?;
        let owner=current_server_owner(&app,&scope,false).map_err(|_|ServerConversationError::native_admission_rejected())?
            .ok_or_else(ServerConversationError::native_admission_rejected)?;
        let host=PersonalConversationHostBinding::from_native_profile(scope.native.owner_person_id.clone(),scope.native.device_id.clone(),
            scope.native.personal_workspace_id.clone(),scope.profile.workspace_database_key().to_owned())?;
        let principal=PersonalConversationPrincipal::from_native_authority(host,scope.native.owner_person_id.clone(),scope.native.device_id.clone(),
            scope.native.personal_workspace_id.clone(),scope.native.native_principal_id.clone(),scope.epoch.clone(),1)?;
        let runtime=app.state::<DesktopInterconnectState>();
        let admission=NativeLocalAdmission {identity:&identity,scope:&scope,principal:&principal,stop:&runtime.keepalive_stopped};
        let author=PdiConversationNativeAuthor::from_native_authority(owner.binding,&principal)?;
        store.send_file_idempotent_native(request,idempotency,expires,&author,&admission)
    })
}

/// Called only by the original local-native settings owner, never a PDI request.
pub(crate) fn set_local_server_pdi_exposure(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    expected_workspace_id: &str,
    exposed: bool,
) -> Result<yichen_contracts::ServerPdiExposureStatus, &'static str> {
    let _owned=register_native_request(app)?;
    let runtime=app.state::<DesktopInterconnectState>();
    let _publication=runtime.server_pdi_projection.write()?;
    let identity=app.state::<DesktopIdentityState>();
    let owner=current_server_owner(app,scope,true)?.ok_or("workspace.not_found")?;
    require_server_pdi_exposure_workspace(&owner.binding.scope(), expected_workspace_id)?;
    let host=PersonalConversationHostBinding::from_native_profile(scope.native.owner_person_id.clone(),scope.native.device_id.clone(),
        scope.native.personal_workspace_id.clone(),scope.profile.workspace_database_key().to_owned()).map_err(|error| conversation_failure(error).0)?;
    let principal=PersonalConversationPrincipal::from_native_authority(host,scope.native.owner_person_id.clone(),scope.native.device_id.clone(),
        scope.native.personal_workspace_id.clone(),scope.native.native_principal_id.clone(),scope.epoch.clone(),1).map_err(|error| conversation_failure(error).0)?;
    let runtime=app.state::<DesktopInterconnectState>();
    let admission=NativeLocalAdmission {identity:&identity,scope,principal:&principal,stop:&runtime.keepalive_stopped};
    owner.store.pdi_v3_set_server_exposure(&principal,&admission,&owner.binding,exposed,ipc::unix_time_ms()?.max(1))
        .map_err(|error| conversation_failure(error).0)?;
    Ok(yichen_contracts::ServerPdiExposureStatus { workspace_id: expected_workspace_id.to_owned(), exposed })
}

pub(crate) fn get_local_server_pdi_exposure(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    expected_workspace_id: &str,
) -> Result<Option<bool>, &'static str> {
    let _owned=register_native_request(app)?;
    let identity=app.state::<DesktopIdentityState>();
    let Some(owner)=current_server_owner(app,scope,false)? else {return Ok(None);};
    require_server_pdi_exposure_workspace(&owner.binding.scope(), expected_workspace_id)?;
    read_server_pdi_exposure(app,scope,&owner).map(Some)
}

/// Host publication policy shared by Server-only roster, scene and byte readers.
/// A broken Server remains an error; only an absent Server has no publication.
pub(crate) fn server_pdi_projection_exposed(app:&AppHandle,scope:&AuthenticatedInterconnectScope)->Result<bool,&'static str>{
    let runtime=app.state::<DesktopInterconnectState>();
    let publication=enter_server_pdi_projection(&runtime)?;
    server_pdi_projection_exposed_unfenced(app,scope,&publication)
}

pub(crate) fn server_pdi_projection_exposed_unfenced(app:&AppHandle,scope:&AuthenticatedInterconnectScope,
    _publication:&std::sync::RwLockReadGuard<'_, ()>)->Result<bool,&'static str>{
    let Some(owner)=current_server_owner(app,scope,false)? else{return Ok(false);};
    read_server_pdi_exposure(app,scope,&owner)
}

pub(crate) fn require_server_pdi_projection(app:&AppHandle,scope:&AuthenticatedInterconnectScope)->Result<(),&'static str>{
    if server_pdi_projection_exposed(app,scope)? {Ok(())} else {Err("workspace.access_denied")}
}

pub(crate) fn require_server_pdi_projection_unfenced(app:&AppHandle,scope:&AuthenticatedInterconnectScope,
    publication:&std::sync::RwLockReadGuard<'_, ()>)->Result<(),&'static str>{
    if server_pdi_projection_exposed_unfenced(app,scope,publication)? {Ok(())} else {Err("workspace.access_denied")}
}

#[cfg(test)]
mod publication_fence_tests {
    use super::ServerPdiProjectionFence;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc};

    #[test]
    fn server_pdi_publication_off_waits_for_inflight_effect_and_rejects_later_reads() {
        let fence=Arc::new(ServerPdiProjectionFence::default());
        let exposed=Arc::new(AtomicBool::new(true));
        let finished=Arc::new(AtomicBool::new(false));
        let (entered_tx,entered_rx)=mpsc::channel();
        let (release_tx,release_rx)=mpsc::channel();
        let (blocked_tx,blocked_rx)=mpsc::channel();
        std::thread::scope(|threads|{
            let fence_read=fence.clone();let exposed_read=exposed.clone();let finished_read=finished.clone();
            let reader=threads.spawn(move||{
                let _publication=fence_read.read().unwrap();
                assert!(exposed_read.load(Ordering::Acquire));
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                assert!(exposed_read.load(Ordering::Acquire),"OFF cannot commit inside an admitted effect");
                finished_read.store(true,Ordering::Release);
            });
            entered_rx.recv().unwrap();
            let fence_write=fence.clone();let exposed_write=exposed.clone();let finished_write=finished.clone();
            let writer=threads.spawn(move||{
                assert!(matches!(fence_write.0.try_write(),Err(std::sync::TryLockError::WouldBlock)));
                blocked_tx.send(()).unwrap();
                let _publication=fence_write.write().unwrap();
                assert!(finished_write.load(Ordering::Acquire));
                exposed_write.store(false,Ordering::Release);
            });
            blocked_rx.recv().unwrap();
            release_tx.send(()).unwrap();
            reader.join().unwrap();writer.join().unwrap();
        });
        let _publication=fence.read().unwrap();
        assert!(!exposed.load(Ordering::Acquire),"a later source read/effect observes committed OFF");
    }

    #[test]
    fn server_pdi_publication_poison_fails_closed() {
        let fence=Arc::new(ServerPdiProjectionFence::default());let writer=fence.clone();
        assert!(std::thread::spawn(move||{
            let _publication=writer.write().unwrap();panic!("owned publication fence fault");
        }).join().is_err());
        assert_eq!(fence.read().unwrap_err(),"workspace.business_unavailable");
        assert_eq!(fence.write().unwrap_err(),"workspace.business_unavailable");
    }
}

fn read_server_pdi_exposure(app:&AppHandle,scope:&AuthenticatedInterconnectScope,owner:&NativePdiServerOwner)->Result<bool,&'static str>{
    let identity=app.state::<DesktopIdentityState>();
    let host=PersonalConversationHostBinding::from_native_profile(scope.native.owner_person_id.clone(),scope.native.device_id.clone(),
        scope.native.personal_workspace_id.clone(),scope.profile.workspace_database_key().to_owned()).map_err(|error|conversation_failure(error).0)?;
    let principal=PersonalConversationPrincipal::from_native_authority(host,scope.native.owner_person_id.clone(),scope.native.device_id.clone(),
        scope.native.personal_workspace_id.clone(),scope.native.native_principal_id.clone(),scope.epoch.clone(),1).map_err(|error|conversation_failure(error).0)?;
    let runtime=app.state::<DesktopInterconnectState>();
    let admission=NativeLocalAdmission {identity:&identity,scope,principal:&principal,stop:&runtime.keepalive_stopped};
    owner.store.pdi_v3_server_exposure(&principal,&admission,&owner.binding,ipc::unix_time_ms()?.max(1))
        .map_err(|error|conversation_failure(error).0)
}

fn require_server_pdi_exposure_workspace(scope: &PdiRelayScopeV1, expected_workspace_id: &str) -> Result<(), &'static str> {
    match scope {
        PdiRelayScopeV1::Server { workspace_id, .. } if workspace_id == expected_workspace_id => Ok(()),
        _ => Err("remote.request_context_changed"),
    }
}

pub(super) struct PendingClientAuthentication {
    client_version: String,
    hello: RemoteHandshakeHello,
    credential: PdiClientPresentation,
    desired_online_ttl_ms: u64,
    challenge: yichen_contracts::RemoteHandshakeChallenge,
    _capacity: yichen_interconnect::RemotePendingPermit,
}

#[derive(Clone, Serialize)]
pub(super) struct SourcePresence {
    handshake_id: String,
    accepted_online_until_unix_ms: u64,
    source_now_unix_ms: u64,
    #[serde(skip)]
    server_relay_failure: Option<PdiRelayScopeStatusV1>,
    #[serde(skip)]
    deadline: Instant,
    #[serde(skip)]
    authenticated_contact: Option<AuthenticatedContact>,
}

#[derive(Clone)]
struct AuthenticatedContact {
    observed_at_unix_ms: u64,
    observed: Instant,
    deadline: Instant,
}

impl AuthenticatedContact {
    fn refreshed(previous: Option<&Self>, now: u64, clock: Instant) -> Result<Self, &'static str> {
        let now = previous.and_then(|previous| previous.project(clock))
            .map_or(now, |previous| now.max(previous.source_now_unix_ms));
        if now == 0 || now.checked_add(PDI_AUTHENTICATED_CONTACT_GRACE_MS).is_none() {
            return Err("workspace.presence_unavailable");
        }
        Ok(Self { observed_at_unix_ms: now, observed: clock,
            deadline: clock.checked_add(Duration::from_millis(PDI_AUTHENTICATED_CONTACT_GRACE_MS))
                .ok_or("workspace.presence_unavailable")? })
    }

    fn project(&self, clock: Instant) -> Option<PdiSourceConnectionObservationV1> {
        let elapsed = u64::try_from(clock.checked_duration_since(self.observed)?.as_millis()).ok()?;
        let until = self.observed_at_unix_ms.checked_add(PDI_AUTHENTICATED_CONTACT_GRACE_MS)?;
        let connected = clock <= self.deadline;
        let mut source_now = self.observed_at_unix_ms.checked_add(elapsed)?;
        if !connected { source_now = source_now.max(until.checked_add(1)?); }
        let result = PdiSourceConnectionObservationV1 {
            connection_state: if connected { PdiSourceConnectionStateV1::Connected }
                else { PdiSourceConnectionStateV1::Disconnected },
            last_authenticated_contact_at_unix_ms: self.observed_at_unix_ms,
            connected_until_unix_ms: until,
            source_now_unix_ms: source_now,
        };
        result.validate().ok()?;
        Some(result)
    }
}

#[derive(Default)]
pub(super) struct PresenceRegistry(Mutex<BTreeMap<(String, String), SourcePresence>>);

impl PresenceRegistry {
    fn server_relay_failure(&self, principal:&PersonalConversationPrincipal)->Result<Option<PdiRelayScopeStatusV1>,&'static str>{
        let entries=self.0.lock().map_err(|_|"workspace.business_unavailable")?;
        Ok(entries.get(&(principal.device_id().to_owned(),principal.source_workspace_id().to_owned()))
            .and_then(|entry|entry.server_relay_failure.clone()))
    }

    fn record_server_relay_result(&self,principal:&PersonalConversationPrincipal,scope:Option<PdiRelayScopeV1>,result:Result<(),(&'static str,bool)>){
        if let Ok(mut entries)=self.0.lock()
            && let Some(entry)=entries.get_mut(&(principal.device_id().to_owned(),principal.source_workspace_id().to_owned())) {
            entry.server_relay_failure=result.err().map(|(code,_)|unavailable_scope(scope,code));
        }
    }

    pub(super) fn remove_device(&self, device: &str) {
        if let Ok(mut entries) = self.0.lock() { entries.retain(|(id, _), _| id != device); }
    }

    fn record(&self, authority: &AuthenticatedPersonalAuthority, handshake_id: &str, ttl: u64, now: u64, version: &str)
        -> Result<(), &'static str> {
        let mut entries = self.0.lock().map_err(|_| "workspace.presence_unavailable")?;
        entries.retain(|_, entry| entry.authenticated_contact.is_some() || entry.deadline > Instant::now());
        let key = (authority.device_id().to_owned(), authority.source_workspace_id().to_owned());
        let added = usize::from(!entries.contains_key(&key));
        if entries.len() + added > MAX_ACTIVE_PEER_SESSIONS {
            return Err("remote.session_capacity_reached");
        }
        let previous = entries.get(&key).and_then(|entry| entry.authenticated_contact.as_ref());
        let authenticated_contact = if version == PDI_CLIENT_V3_VERSION {
            Some(AuthenticatedContact::refreshed(previous,ipc::unix_time_ms()?.max(1),Instant::now())?)
        } else { previous.cloned() };
        let presence = SourcePresence {
            server_relay_failure: None,
            handshake_id: format!("{}:{handshake_id}", authority.handshake_sequence()),
            accepted_online_until_unix_ms: now.checked_add(ttl).ok_or("workspace.presence_unavailable")?,
            source_now_unix_ms: now,
            deadline: Instant::now() + Duration::from_millis(ttl),
            authenticated_contact,
        };
        entries.insert(key, presence);
        Ok(())
    }

    pub(super) fn get(&self, device: &str, workspace: &str, now: u64) -> Option<SourcePresence> {
        self.0.lock().ok()?.get(&(device.to_owned(), workspace.to_owned()))
            .filter(|entry| entry.deadline > Instant::now()).cloned().map(|mut entry| {
                entry.source_now_unix_ms = now;
                entry
            })
    }

    fn project(&self, contact: (&str, &str), host: (&str, &str), recipient: (&str, &str), now: u64)
        -> Option<SourcePresence> {
        // A bilateral proof also confirms its host, but its negotiated lease
        // belongs to this recipient, not to another phone's host projection.
        let source = if contact == host { recipient } else { contact };
        self.get(source.0, source.1, now)
    }

    fn observe_authenticated_contact(&self, authority: &AuthenticatedPersonalAuthority, now: u64)
        -> Result<u64, &'static str> {
        let mut entries = self.0.lock().map_err(|_| "workspace.presence_unavailable")?;
        let entry = entries.get_mut(&(authority.device_id().to_owned(),authority.source_workspace_id().to_owned()))
            .filter(|entry| entry.handshake_id.starts_with(&format!("{}:",authority.handshake_sequence())))
            .ok_or("workspace.presence_unavailable")?;
        let contact = AuthenticatedContact::refreshed(entry.authenticated_contact.as_ref(),now,Instant::now())?;
        let observed = contact.observed_at_unix_ms;
        entry.authenticated_contact = Some(contact);
        Ok(observed)
    }

    fn connection(&self, device: &str, workspace: &str, clock: Instant)
        -> Option<PdiSourceConnectionObservationV1> {
        self.0.lock().ok()?.get(&(device.to_owned(),workspace.to_owned()))?
            .authenticated_contact.as_ref()?.project(clock)
    }

    fn project_connection(&self, contact: (&str,&str), host: (&str,&str), recipient: (&str,&str), clock: Instant)
        -> Option<PdiSourceConnectionObservationV1> {
        let source = if contact == host { recipient } else { contact };
        self.connection(source.0,source.1,clock)
    }

    fn connection_snapshot(&self, sources:&[PdiPersonalRosterSourceV1], clock:Instant)
        -> Result<std::collections::HashMap<(String,String),PdiSourceConnectionObservationV1>,&'static str> {
        let entries=self.0.lock().map_err(|_|"workspace.presence_unavailable")?;
        Ok(sources.iter().filter(|source|source.authorization==PdiPersonalRosterAuthorizationV1::Authorized)
            .filter_map(|source| {
                let key=(source.source_ref.device_id.clone(),source.source_ref.source_workspace_id.clone());
                let connection=entries.get(&key)?.authenticated_contact.as_ref()?.project(clock)?;
                Some((key,connection))
            }).collect())
    }
}

pub(crate) fn server_roster_projection_provider(app:AppHandle) -> crate::remote_capability_adapter::ServerRosterProjection {
    Arc::new(move |page| {
        let identity=app.state::<DesktopIdentityState>();
        let scope=identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        let license=app.state::<DesktopPostgresState>().primary_server_public_license()?;
        if page.workspace_id!=license.claims.workspace_id || page.server_id!=license.claims.server_id {
            return Err("workspace.source_mismatch");
        }
        let runtime=app.state::<DesktopInterconnectState>();
        let host=host_source_ref(&scope);
        let prepared=runtime.personal_trust.prepare_roster_projection_read(&scope.profile,&host,PdiPersonalRosterAudienceV1::CurrentProjection)?;
        let context=runtime.inner.lock().map_err(|_|"interconnect.runtime_unavailable")?.personal.as_ref()
            .filter(|listener|listener.context.host_scope.epoch==scope.epoch
                && listener.context.workspace_id==host.source_workspace_id).map(|listener|listener.context.clone());
        let connections=context.map(|context|context.pdi_presence.connection_snapshot(prepared.sources(),Instant::now()))
            .transpose()?.unwrap_or_default();
        let _native=identity.enter_interconnect_commit(&scope)?;
        let _trust=runtime.personal_trust.enter_roster_projection_read(&prepared)?;
        for entry in &mut page.entries {
            if let yichen_contracts::ServerConversationRosterSource::NativeSoftware {source_ref,..}=&entry.source {
                entry.connection=if source_ref.person_id==host.person_id && source_ref.software_id=="beichen" {
                    connections.get(&(source_ref.device_id.clone(),source_ref.source_workspace_id.clone())).cloned()
                } else {None};
            }
        }
        page.validate().map_err(|_|"remote.capability_response_invalid")
    })
}

fn host_source_ref(scope: &AuthenticatedInterconnectScope) -> PdiHostSourceRefV1 {
    PdiHostSourceRefV1 { person_id:scope.native.owner_person_id.clone(),
        device_id:scope.native.device_id.clone(),source_workspace_id:scope.native.personal_workspace_id.clone() }
}

fn sending_source_ref(authority: &AuthenticatedPersonalAuthority) -> PdiSoftwareSourceRefV1 {
    PdiSoftwareSourceRefV1 { person_id:authority.person_id().to_owned(),device_id:authority.device_id().to_owned(),
        source_workspace_id:authority.source_workspace_id().to_owned(),software_id:"beichen".to_owned() }
}

fn assemble_roster(
    host: PdiHostSourceRefV1, audience: PdiPersonalRosterAudienceV1,
    mut entries: Vec<PdiPersonalRosterSourceV1>, profiles: Vec<yichen_server::PersonalConversationRosterProfile>,
    presence: Option<&PresenceRegistry>, recipient: Option<(&str,&str)>, now: u64, clock: Instant,
) -> Result<PdiPersonalRosterV1, (&'static str,bool)> {
    for entry in &mut entries {
        if let Some(profile) = profiles.iter().find(|profile|
            profile.source_device_id == entry.source_ref.device_id
                && profile.source_workspace_id == entry.source_ref.source_workspace_id) {
            entry.beichen = Some(profile.profile.clone());
        }
        if entry.authorization == PdiPersonalRosterAuthorizationV1::Authorized
            && let Some(presence) = presence {
            entry.connection = if let Some(recipient) = recipient {
                presence.project_connection((&entry.source_ref.device_id,&entry.source_ref.source_workspace_id),
                    (&host.device_id,&host.source_workspace_id),recipient,clock)
            } else if !entry.is_current_host {
                presence.connection(&entry.source_ref.device_id,&entry.source_ref.source_workspace_id,clock)
            } else {None};
        }
    }
    let result = PdiPersonalRosterV1 {version:1,host_source_ref:host,audience,
        history_coverage:PdiPersonalRosterHistoryCoverageV1::Unknown,source_now_unix_ms:now,entries};
    result.validate().map_err(|_| ("workspace.business_unavailable",false))?;
    Ok(result)
}

pub(crate) fn native_personal_roster(
    app: &AppHandle, scope: &AuthenticatedInterconnectScope,
) -> Result<PdiPersonalRosterV1, (&'static str,bool)> {
    let _owned = register_native_request(app).map_err(|code| (code,false))?;
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope).map_err(|code| (code,false))?;
    let runtime = app.state::<DesktopInterconnectState>();
    let host = host_source_ref(scope);
    let prepared = runtime.personal_trust.prepare_roster_projection_read(&scope.profile,&host,PdiPersonalRosterAudienceV1::OwnerHistory)
        .map_err(|code| (code,false))?;
    let context = runtime.inner.lock().map_err(|_| ("interconnect.runtime_unavailable",false))?
        .personal.as_ref().filter(|listener| listener.context.host_scope.epoch == scope.epoch
            && listener.context.workspace_id == scope.native.personal_workspace_id)
        .map(|listener| listener.context.clone());
    let profiles = with_native_owner(app,scope,|store,principal,admission|
        store.personal_roster_profiles(principal,admission))?;
    let result = assemble_roster(host,PdiPersonalRosterAudienceV1::OwnerHistory,prepared.sources().to_vec(),profiles,
        context.as_ref().map(|context| &context.pdi_presence),None,ipc::unix_time_ms().map_err(|code|(code,false))?.max(1),Instant::now())?;
    let _native = identity.enter_interconnect_commit(scope).map_err(|code| (code,false))?;
    let _trust = runtime.personal_trust.enter_roster_projection_read(&prepared).map_err(|code| (code,false))?;
    Ok(result)
}

pub(super) fn check_host_scope(context: &PeerHostContext, stop: &AtomicBool) -> Result<(), &'static str> {
    if stop.load(Ordering::Acquire) { return Err("personal.link_listener_stopped"); }
    let app = context.app_handle.as_ref().ok_or("personal.link_runtime_unavailable")?;
    app.state::<DesktopIdentityState>().check_interconnect_scope(&context.host_scope)
}

fn accept_online_ttl(desired: u64) -> Result<u64, &'static str> {
    if !(yichen_contracts::PDI_CLIENT_MIN_ONLINE_TTL_MS..=PDI_CLIENT_MAX_ONLINE_TTL_MS).contains(&desired) {
        return Err("workspace.incompatible");
    }
    // Source policy permits the documented battery-saving interval, but never
    // a lease beyond its own fixed maximum. Reads do not call this function.
    Ok(desired.min(PDI_CLIENT_MAX_ONLINE_TTL_MS))
}

pub(crate) const PDI_LEGACY_SETTLEMENT_REQUIRED: &str = "workspace.legacy_settlement_required";

fn client_capabilities(version: &str) -> Result<Vec<String>, &'static str> {
    let capabilities: &[&str] = match version {
        PDI_CLIENT_VERSION => &PDI_CLIENT_CAPABILITIES,
        PDI_CLIENT_V3_VERSION => &PDI_CLIENT_V3_CAPABILITIES,
        _ => return Err("workspace.incompatible"),
    };
    Ok(capabilities.iter().map(|value| (*value).to_owned()).collect())
}

pub(super) fn begin_client(
    context: &PeerHostContext, stop: &AtomicBool, version: &str,
    hello: &RemoteHandshakeHello, credential: &PdiClientPresentation, desired: u64, now: u64,
) -> Result<RemoteWireResponse, &'static str> {
    let capabilities = client_capabilities(version)?;
    if credential.client_version != version { return Err("workspace.credential_binding_mismatch"); }
    yichen_contracts::validate_pdi_client_begin(hello, credential, desired)
        .map_err(|_| "workspace.credential_binding_mismatch")?;
    check_host_scope(context, stop)?;
    yichen_interconnect::verify_pdi_client_presentation(
        context.host_identity.identity_public_key(), &context.host_device_id, &context.workspace_id,
        hello, credential, now,
    )?;
    let bytes = serde_json::to_vec(&(hello, credential)).map_err(|_| "remote.request_invalid")?.len();
    let capacity = context.pdi_budget.try_pending(bytes).map_err(|_| "workspace.rate_limited")?;
    let mut pending = context.pdi_pending.lock().map_err(|_| "remote.challenge_unavailable")?;
    pending.retain(|_, entry| entry.challenge.expires_at_unix_ms > now);
    if pending.values().any(|entry| entry.hello.handshake_id == hello.handshake_id) {
        return Err("remote.authentication_rejected");
    }
    let challenge = context.challenges.lock().map_err(|_| "remote.challenge_unavailable")?
        .issue(hello, &context.host_device_id, &context.workspace_id, now, CHALLENGE_TTL_MS)
        .map_err(|_| "remote.challenge_rejected")?;
    pending.insert(challenge.challenge_id.clone(), PendingClientAuthentication {
        client_version: version.to_owned(),
        hello: hello.clone(), credential: credential.clone(), desired_online_ttl_ms: desired,
        challenge: challenge.clone(), _capacity: capacity,
    });
    Ok(RemoteWireResponse::PdiClientChallenge {
        client_version: version.into(), challenge: Box::new(challenge), capabilities,
    })
}

pub(super) fn complete_client(
    context: &PeerHostContext, stop: &AtomicBool, version: &str,
    completion: &PdiClientCompletion, now: u64,
) -> Result<RemoteWireResponse, &'static str> {
    let capabilities = client_capabilities(version)?;
    if completion.credential.client_version != version { return Err("workspace.credential_binding_mismatch"); }
    completion.validate().map_err(|_| "remote.authentication_rejected")?;
    check_host_scope(context, stop)?;
    let pending = context.pdi_pending.lock().map_err(|_| "remote.challenge_unavailable")?
        .remove(&completion.challenge.challenge_id).ok_or("remote.authentication_rejected")?;
    if pending.client_version != version || pending.challenge != completion.challenge || pending.hello != completion.hello
        || pending.credential != completion.credential
        || pending.desired_online_ttl_ms != completion.desired_online_ttl_ms
        || pending.challenge.expires_at_unix_ms <= now {
        return Err("remote.authentication_rejected");
    }
    let authority = match context.trust.authenticate_client_only(
        context.host_identity.identity_public_key(), &context.host_device_id, &context.workspace_id,
        &completion.hello, &completion.credential, now,
        |peer| context.challenges.lock().map_err(|_| "remote.challenge_unavailable")?
            .verify_and_consume(&completion.hello, &completion.challenge, &completion.proof, peer.license(), now)
            .map_err(|_| "remote.authentication_rejected"),
    )? {
        PersonalPdiHostDecision::Trusted(authority) => authority,
        PersonalPdiHostDecision::ApprovalRequired { application_id, requested_at_unix_ms } => {
            return Ok(RemoteWireResponse::PersonalDeviceApprovalPending {
                pending: Box::new(PersonalDeviceApprovalPending {
                    application_id, workspace_id: context.workspace_id.clone(), requested_at_unix_ms,
                }),
            });
        }
    };
    let app = context.app_handle.as_ref().ok_or("personal.link_runtime_unavailable")?;
    let identity = app.state::<DesktopIdentityState>();
    let prepared = context.trust.prepare_personal_session_authorization(&authority)?;
    let authority = prepared.current_authority().clone();
    let accepted_ttl = accept_online_ttl(completion.desired_online_ttl_ms)?;
    let session = RemoteAuthenticatedSession {
        schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
        session_id: random_hex::<16>(&context.crypto)?, kind: RemoteAuthenticatedSessionKind::TrustedDevice,
        server_id: None, workspace_id: context.workspace_id.clone(),
        person_id: authority.person_id().to_owned(), device_id: authority.device_id().to_owned(), member_id: None,
        granted_capabilities: capabilities,
        policy_generation: authority.trust_generation(), created_at_unix_ms: now,
        idle_expires_at_unix_ms: now.checked_add(PDI_CLIENT_SESSION_IDLE_MS).ok_or("remote.session_invalid")?,
        expires_at_unix_ms: now.checked_add(PDI_CLIENT_SESSION_ABSOLUTE_MS).ok_or("remote.session_invalid")?,
    };
    let result = PdiClientAuthenticationResult {
        session: session.clone(), source_device_id: context.host_device_id.clone(),
        source_workspace_id: context.workspace_id.clone(), accepted_online_ttl_ms: accepted_ttl,
        handshake_sequence: authority.handshake_sequence(),
    };
    result.validate_for_version(version).map_err(|_| "remote.session_invalid")?;
    let install = || {
        let mut sessions = context.sessions.lock().map_err(|_| "remote.session_unavailable")?;
        sessions.retain(|_, existing| existing.idle_expires_at_unix_ms > now
            && existing.expires_at_unix_ms > now
            && (existing.person_id != session.person_id || existing.device_id != session.device_id
                || !matches!(existing.binding, PeerSessionBinding::PdiClient { .. })));
        if sessions.len() >= MAX_ACTIVE_PEER_SESSIONS { return Err("remote.session_capacity_reached"); }
        context.pdi_presence.record(&authority, &completion.hello.handshake_id, accepted_ttl, now, version)?;
        sessions.insert(session.session_id.clone(), PeerSession {
            person_id: session.person_id.clone(), device_id: session.device_id.clone(),
            device_public_key: authority.device_public_key().to_owned(),
            binding: PeerSessionBinding::PdiClient { authority: authority.clone(), client_version:version.to_owned(),
                capabilities:session.granted_capabilities.clone() },
            channel_identity_associated: false, idle_expires_at_unix_ms: session.idle_expires_at_unix_ms,
            expires_at_unix_ms: session.expires_at_unix_ms,
        });
        Ok(RemoteWireResponse::PdiClientAuthenticated {client_version:version.into(),result:Box::new(result)})
    };
    if version == PDI_CLIENT_V3_VERSION {
        let principal = conversation_principal(context,&authority).map_err(|error| error.0)?;
        let admission = NativeConversationAdmission {identity:&identity,scope:&context.host_scope,trust:&context.trust,prepared,
            idle_expires_at_unix_ms:session.idle_expires_at_unix_ms,expires_at_unix_ms:session.expires_at_unix_ms,
            principal:&principal,stop,session_fence:None};
        let store = conversation_store(context,stop)?;
        let scope = PdiRelayScopeV1::Personal {workspace_id:context.workspace_id.clone()};
        let install = || {
            let _guard = admission.enter(&principal).map_err(|_| "remote.authentication_rejected")?;
            install()
        };
        store.pdi_v3_with_legacy_settled(&principal,&admission,&scope,None,now,|| {
            // The outer original advisory key is still held while the session
            // is replaced. There is no legacy pull/start window after the gate.
            // Optional Server activation has its own legacy gate below. It
            // cannot prevent installation of a healthy Personal session.
            install()
        }).map_err(|error| conversation_failure(error).0)?
    } else {
        let _native = identity.enter_interconnect_commit(&context.host_scope)?;
        let _trust = context.trust.enter_authorized_personal_session(&prepared)?;
        install()
    }
}

struct NativePdiSessionFence<'a> {
    sessions: &'a Mutex<BTreeMap<String,PeerSession>>, session_id: &'a str, snapshot: &'a PeerSession,
}

struct NativeConversationAdmission<'a> {
    identity: &'a DesktopIdentityState,
    scope: &'a AuthenticatedInterconnectScope,
    trust: &'a PersonalDeviceTrustRuntime,
    prepared: PreparedPersonalSessionAuthorization<'a>,
    idle_expires_at_unix_ms: u64,
    expires_at_unix_ms: u64,
    principal: &'a PersonalConversationPrincipal,
    stop: &'a AtomicBool,
    session_fence: Option<NativePdiSessionFence<'a>>,
}

impl PersonalConversationAdmission for NativeConversationAdmission<'_> {
    type Guard<'a> = (crate::auth::NativeInterconnectCommitGuard<'a>, PersonalSessionAuthorizationGuard<'a>,
        Option<std::sync::MutexGuard<'a,BTreeMap<String,PeerSession>>>) where Self: 'a;
    fn enter<'a>(&'a self, principal: &PersonalConversationPrincipal) -> Result<Self::Guard<'a>, ServerConversationError> {
        let denied = ServerConversationError::native_admission_rejected;
        if principal != self.principal || principal.identity_epoch() != self.scope.epoch
            || self.stop.load(Ordering::Acquire) { return Err(denied()); }
        let native = self.identity.enter_interconnect_commit(self.scope).map_err(|_| denied())?;
        let trust = self.trust.enter_authorized_personal_session(&self.prepared).map_err(|_| denied())?;
        let now = ipc::unix_time_ms().map_err(|_| denied())?;
        if trust.current_authority().person_id() != principal.person_id()
            || trust.current_authority().device_id() != principal.device_id()
            || trust.current_authority().source_workspace_id() != principal.source_workspace_id()
            || trust.current_authority().trust_generation() < principal.trust_generation()
            || !session_is_live(self.idle_expires_at_unix_ms, self.expires_at_unix_ms, now)
            || self.stop.load(Ordering::Acquire) { return Err(denied()); }
        let sessions = if let Some(fence) = &self.session_fence {
            let sessions = fence.sessions.lock().map_err(|_| denied())?;
            if !session_matches_prepared_snapshot(sessions.get(fence.session_id), fence.snapshot, now) {
                return Err(denied());
            }
            Some(sessions)
        } else {None};
        Ok((native, trust, sessions))
    }
}

fn session_is_live(idle_expires: u64, absolute_expires: u64, now: u64) -> bool {
    now < idle_expires && now < absolute_expires
}

fn session_matches_prepared_snapshot(current: Option<&PeerSession>, snapshot: &PeerSession, now: u64) -> bool {
    current.is_some_and(|current| current.binding == snapshot.binding
        && current.person_id == snapshot.person_id && current.device_id == snapshot.device_id
        && current.device_public_key == snapshot.device_public_key
        && current.expires_at_unix_ms == snapshot.expires_at_unix_ms
        && session_is_live(current.idle_expires_at_unix_ms, current.expires_at_unix_ms, now))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page { cursor: Option<String>, limit: u16 }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct History {
    pub(super) conversation_id: String,
    pub(super) cursor: Option<String>,
    pub(super) limit: u16,
}
#[derive(Deserialize,Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LivePoll { pub(crate) conversation_id:String, pub(crate) epoch:String }
impl LivePoll {
    pub(crate) fn validate(&self)->Result<(),&'static str> {
        if self.conversation_id.len()!=32 || !self.conversation_id.bytes().all(|value|value.is_ascii_digit() || (b'a'..=b'f').contains(&value))
            || self.epoch.is_empty() || self.epoch.len()>128 || !self.epoch.is_ascii()
            || self.epoch.chars().any(|value|value.is_control() || value.is_whitespace()) {
            return Err("workspace.invalid_request");
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt { mutation_id: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupReceipt { mutation_id: String, expected_request_fingerprint: Option<String> }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventSource { event_id: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AiReceipt { publication_id: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile { actor_id: String, source_device_id: String, source_workspace_id: String, revision: Option<String> }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ack { event_ids: Vec<String> }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopAccepting { accepting: bool }

fn parse<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, &'static str> {
    serde_json::from_value(value.clone()).map_err(|_| "workspace.invalid_request")
}

pub(super) fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(values) => Value::Object(values.iter().map(|(key, value)| (key.clone(), canonical(value)))
            .collect::<BTreeMap<_, _>>().into_iter().collect()),
        Value::Array(values) => Value::Array(values.iter().map(canonical).collect()),
        value => value.clone(),
    }
}

pub(super) fn canonical_digest(value: &Value) -> Result<String, &'static str> {
    Ok(hex(&Sha256::digest(serde_json::to_vec(&canonical(value)).map_err(|_| "workspace.invalid_request")?)))
}

pub(super) fn validate_business_request(request: &RemoteRequestEnvelope<Value>) -> Result<(), &'static str> {
    if conversation_media::handles(&request.operation) {
        return conversation_media::validate(request);
    }
    if super::personal_appearance::handles(&request.operation) {
        return super::personal_appearance::validate_request(request);
    }
    request.validate().map_err(|_| "workspace.invalid_request")?;
    match request.operation.as_str() {
        yichen_interconnect::client::KEEPALIVE_OPERATION => { let _: PdiConnectionKeepaliveRequestV1 = parse(&request.payload)?; }
        "pdi.roster" => { let _: PdiPersonalRosterRequestV1 = parse(&request.payload)?; }
        "pdi.scope_status" => { let _: PdiRelayScopeStatusRequestV1 = parse(&request.payload)?; }
        "pdi.content_capabilities" | "pdi.presentation_capabilities_v1" => {
            let _: PdiRelayScopesRequestV1 = parse(&request.payload)?;
        }
        "pdi.presentation_history_v1" => { let _: History = parse(&request.payload)?; }
        "pdi.live_poll" => { let value:LivePoll=parse(&request.payload)?; value.validate()?; }
        _ => {},
    }
    let mutation = match request.operation.as_str() {
        "pdi.session_list" | "pdi.directory" | "pdi.history" | "pdi.receipt" | "pdi.profile" | "pdi.pull" | "pdi.ai_receipt"
        | "pdi.participants" | "pdi.groups" | "pdi.group_members" | "pdi.group_receipt"
        | "pdi.event_source" | "pdi.relay_scopes" | "pdi.scope_status" | "pdi.roster" | "pdi.live_poll"
        | "pdi.content_capabilities" | "pdi.content_history_v1" | "pdi.content_receipt_v1"
        | "pdi.presentation_capabilities_v1" | "pdi.presentation_history_v1"
        | "pdi.content_event_source_v1"
        | "pdi.file_capabilities_v1" | "pdi.file_prepare_v1" | "pdi.file_receipt_v1" | "pdi.file_metadata_v1"
        | yichen_interconnect::client::KEEPALIVE_OPERATION => false,
        "pdi.session_create" | "pdi.session_rename" | "pdi.session_close" | "pdi.publish" | "pdi.profile_publish" | "pdi.ack" | "pdi.ai_publish"
        | "pdi.content_publish_v1" | "pdi.content_ai_publish_v1"
        | "pdi.file_publish_v1"
        | "pdi.start_accepting" | "pdi.stop_accepting" | "pdi.group_create" | "pdi.group_dissolve" => true,
        _ => return Err("remote.unsupported_operation"),
    };
    if (request.effect == RemoteRequestEffect::Mutation) != mutation { return Err("workspace.invalid_request"); }
    if mutation {
        let idempotency = request.idempotency.as_ref().ok_or("remote.idempotency_required")?;
        let stable = match request.operation.as_str() {
            "pdi.session_create" | "pdi.session_rename" | "pdi.session_close" | "pdi.publish" | "pdi.group_create" | "pdi.group_dissolve" =>
                Some(request.payload.get("mutation_id").and_then(Value::as_str)
                    .ok_or("workspace.invalid_request")?.to_owned()),
            "pdi.ai_publish" => request.payload.get("publication_id").and_then(Value::as_str).map(str::to_owned),
            "pdi.content_ai_publish_v1"=>request.payload.get("publication_id").and_then(Value::as_str).map(str::to_owned),
            "pdi.content_publish_v1"=>Some(request.payload.pointer("/request/mutation_id").and_then(Value::as_str).ok_or("workspace.invalid_request")?.to_owned()),
            "pdi.file_publish_v1"=>Some(request.payload.pointer("/request/mutation_id").and_then(Value::as_str).ok_or("workspace.invalid_request")?.to_owned()),
            // profile_publish has a device-bound key, verified in dispatch.
            "pdi.profile_publish" => None,
            _ => Some(serde_json::to_string(&canonical(&request.payload)).map_err(|_| "workspace.invalid_request")?),
        };
        if idempotency.scope != request.operation || idempotency.request_fingerprint != canonical_digest(&request.payload)?
            || stable.as_ref().is_some_and(|id| hex(&Sha256::digest(id.as_bytes()))[..32] != idempotency.key) {
            return Err("remote.idempotency_binding_invalid");
        }
    } else if request.idempotency.is_some() { return Err("workspace.invalid_request"); }
    Ok(())
}

pub(super) fn handle_session_request(
    request: &RemoteRequestEnvelope<Value>, context: &PeerHostContext, stop: &AtomicBool, now: u64,
) -> Result<RemoteWireResponse, &'static str> {
    let outcome = dispatch_session_request(request, context, stop, now);
    let (mut response, origin) = match outcome {
        Ok((data, origin)) => (successful_remote_response(request, data, now), origin),
        Err((code, unknown)) => {
            let RemoteWireResponse::Failure { mut error } = failure_response(code) else { unreachable!() };
            error.trace_id = request.trace.trace_id.clone();
            error.safe_params.insert("outcome_unknown".into(), SafeValue::Boolean(unknown));
            (RemoteResponseEnvelope {
                protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION, trace: request.trace.clone(),
                request_id: request.request_id.clone(), server_time_unix_ms: now,
                outcome: RemoteResponseOutcome::Failed { error }, idempotency: None,
            }, None)
        }
    };
    if matches!(response.outcome, RemoteResponseOutcome::Succeeded { .. }) {
        response.idempotency = request.idempotency.as_ref().map(|idempotency|
            IdempotencyResult::new(idempotency.key.clone(), origin.unwrap_or(IdempotencyResultOrigin::Executed)))
            .transpose().map_err(|_| "remote.idempotency_invalid")?;
    }
    Ok(RemoteWireResponse::Session { response: Box::new(response) })
}

fn dispatch_session_request(
    request: &RemoteRequestEnvelope<Value>, context: &PeerHostContext, stop: &AtomicBool, now: u64,
) -> Result<(Value, Option<IdempotencyResultOrigin>), (&'static str, bool)> {
    let known = |code| (code, false);
    validate_business_request(request).map_err(known)?;
    check_host_scope(context, stop).map_err(known)?;
    if conversation_media::handles(&request.operation) {
        return conversation_media::dispatch(request,context,stop,now).map(|data| (data, None));
    }
    if super::personal_appearance::handles(&request.operation) {
        return super::personal_appearance::dispatch(request, context, stop, now).map(|data| (data, None));
    }
    if request.workspace_id != context.workspace_id { return Err(known("workspace.source_mismatch")); }
    let RemoteRequestScope::Session { session_id } = &request.scope else { return Err(known("remote.session_required")); };
    let snapshot = {
        let mut sessions = context.sessions.lock().map_err(|_| known("remote.session_unavailable"))?;
        sessions.retain(|_, value| value.idle_expires_at_unix_ms > now && value.expires_at_unix_ms > now);
        sessions.get(session_id).cloned().ok_or(known("remote.session_expired"))?
    };
    let PeerSessionBinding::PdiClient { authority,client_version,capabilities } = &snapshot.binding else { return Err(known("workspace.incompatible")); };
    yichen_contracts::validate_pdi_client_capabilities_for_version(client_version,capabilities)
        .map_err(|_|known("workspace.incompatible"))?;
    let prepared = context.trust.prepare_personal_session_authorization(authority).map_err(known)?;
    let authority = prepared.current_authority().clone();
    if request.operation == "pdi.group_create"
        && matches!(authority.device_type(), DeviceType::Phone | DeviceType::Tablet)
    {
        return Err(known("remote.capability_forbidden"));
    }
    let app = context.app_handle.as_ref().ok_or(known("personal.link_runtime_unavailable"))?;
    let identity = app.state::<DesktopIdentityState>();
    let principal = conversation_principal(context,&authority)?;
    let admission = NativeConversationAdmission {
        identity: &identity, scope: &context.host_scope, trust: &context.trust, prepared,
        idle_expires_at_unix_ms: snapshot.idle_expires_at_unix_ms, expires_at_unix_ms: snapshot.expires_at_unix_ms,
        principal: &principal, stop, session_fence:Some(NativePdiSessionFence {sessions:&context.sessions,session_id,snapshot:&snapshot}),
    };
    if request.operation == yichen_interconnect::client::KEEPALIVE_OPERATION {
        if client_version != PDI_CLIENT_V3_VERSION { return Err(known("remote.unsupported_operation")); }
        let ack = {
            let _guard = admission.enter(&principal).map_err(conversation_failure)?;
            let observed_at_unix_ms = context.pdi_presence.observe_authenticated_contact(&authority,
                ipc::unix_time_ms().map_err(known)?.max(1)).map_err(known)?;
            PdiConnectionKeepaliveAckV1 {host_source_ref:host_source_ref(&context.host_scope),
                source_ref:sending_source_ref(&authority),observed_at_unix_ms}
        };
        ack.validate().map_err(|_|known("workspace.source_mismatch"))?;
        refresh_session_after_result(context,session_id,&snapshot,now);
        return serialize(ack).map(|data| (data, None));
    }
    let reply_to = match request.operation.as_str() {
        "pdi.publish" => request.payload.get("reply_to_message_id"),
        "pdi.file_publish_v1" => request.payload.pointer("/request/reply_to_message_id"),
        _ => None,
    };
    if client_version != PDI_CLIENT_V3_VERSION
        && (request.operation.starts_with("pdi.content_")
            || matches!(request.operation.as_str(), "pdi.presentation_capabilities_v1" | "pdi.presentation_history_v1")
            || reply_to.is_some_and(|value| !value.is_null()))
    {
        return Err(known("remote.unsupported_operation"));
    }
    let store = conversation_store(context, stop).map_err(known)?;
    let mut origin = None;
    let data = if client_version==PDI_CLIENT_V3_VERSION
        && let Some(value)=dispatch_v3_relay(request,context,&app,&principal,&admission,&store,now)? {value}
    else {match request.operation.as_str() {
        "pdi.relay_scopes" | "pdi.scope_status" => return Err(known("remote.unsupported_operation")),
        "pdi.roster" => {
            if client_version != PDI_CLIENT_V3_VERSION { return Err(known("remote.unsupported_operation")); }
            let host = host_source_ref(&context.host_scope);
            let entries = context.trust.roster_sources(&context.host_scope.profile,&host,PdiPersonalRosterAudienceV1::CurrentProjection)
                .map_err(known)?;
            let profiles = store.personal_roster_profiles(&principal,&admission).map_err(conversation_failure)?;
            let roster = assemble_roster(host,PdiPersonalRosterAudienceV1::CurrentProjection,entries,profiles,
                Some(&context.pdi_presence),Some((authority.device_id(),authority.source_workspace_id())),now,Instant::now())?;
            let _guard = admission.enter(&principal).map_err(conversation_failure)?;
            serialize(roster)?
        }
        "pdi.directory" => {
            let page: Page = parse(&request.payload).map_err(known)?;
            let directory = store.personal_directory(&principal, &admission, page.cursor.as_deref(), page.limit, now)
                .map_err(conversation_failure)?;
            let mut value = serialize(directory)?;
            if let Some(contacts) = value.get_mut("contacts").and_then(Value::as_array_mut) {
                for contact in contacts {
                    if client_version == PDI_CLIENT_V3_VERSION {
                        let connection = contact.get("source_device_id").and_then(Value::as_str)
                            .zip(contact.get("source_workspace_id").and_then(Value::as_str))
                            .and_then(|source| context.pdi_presence.project_connection(source,
                                (&context.host_device_id,&context.workspace_id),
                                (authority.device_id(),authority.source_workspace_id()),Instant::now()));
                        contact["source_connection"] = serialize(connection)?;
                    }
                    let presence = contact.get("source_device_id").and_then(Value::as_str)
                        .zip(contact.get("source_workspace_id").and_then(Value::as_str))
                        .and_then(|source| context.pdi_presence.project(source,
                            (&context.host_device_id, &context.workspace_id),
                            (authority.device_id(), authority.source_workspace_id()), now));
                    if let Some(presence) = presence { contact["source_presence"] = serialize(presence)?; }
                }
            }
            value
        }
        "pdi.history" => { let page: History = parse(&request.payload).map_err(known)?;
            serialize(store.personal_history(&principal, &admission, &page.conversation_id, page.cursor.as_deref(), page.limit, now)
                .map_err(conversation_failure)?)? }
        "pdi.content_capabilities"=>{
            let _:PdiRelayScopesRequestV1=parse(&request.payload).map_err(known)?;
            let _guard=admission.enter(&principal).map_err(conversation_failure)?;
            serialize(yichen_contracts::ConversationContentCapabilitiesV1::default())?
        }
        "pdi.content_history_v1"=>{
            let page:History=parse(&request.payload).map_err(known)?;
            serialize_relay_read(store.personal_content_history(&principal,&admission,&page.conversation_id,page.cursor.as_deref(),page.limit,now).map_err(conversation_read_failure)?)?
        }
        "pdi.presentation_capabilities_v1" => {
            let _guard = admission.enter(&principal).map_err(conversation_read_failure)?;
            serialize_relay_read(PersonalConversationPresentationCapabilitiesV1::supported())?
        }
        "pdi.presentation_history_v1" => {
            let page: History = parse(&request.payload).map_err(known)?;
            serialize_relay_read(store.personal_presentation_history(
                &principal, &admission, &page.conversation_id, page.cursor.as_deref(), page.limit, now,
            ).map_err(conversation_read_failure)?)?
        }
        "pdi.file_capabilities_v1"=>{
            let _:PdiRelayScopesRequestV1=parse(&request.payload).map_err(known)?;
            serialize(yichen_contracts::ConversationFilesCapabilitiesV1::default())?
        }
        "pdi.file_prepare_v1"=>{
            let value:yichen_contracts::PersonalConversationFilePrepareArgumentsV1=parse(&request.payload).map_err(known)?;
            serialize_relay_read(store.personal_file_prepare(&principal,&admission,&value.conversation_id,now).map_err(conversation_read_failure)?)?
        }
        "pdi.file_publish_v1"=>{
            let value:yichen_server::PersonalConversationFilePublishV1=parse(&request.payload).map_err(known)?;
            serialize(store.personal_file_publish(&principal,&admission,&value,now).map_err(conversation_failure)?)?
        }
        "pdi.file_receipt_v1"=>{
            let value:yichen_contracts::ConversationFileReceiptArgumentsV1=parse(&request.payload).map_err(known)?;
            serialize_relay_read(store.personal_file_receipt(&principal,&admission,&value.mutation_id,&value.request_fingerprint,now).map_err(conversation_read_failure)?)?
        }
        "pdi.file_metadata_v1"=>{
            let value:yichen_contracts::ConversationFileMetadataArgumentsV1=parse(&request.payload).map_err(known)?;
            serialize_relay_read(store.personal_file_metadata(&principal,&admission,&value.conversation_id,&value.message_ids,now).map_err(conversation_read_failure)?)?
        }
        "pdi.content_publish_v1"=>{
            let value:yichen_server::PersonalConversationContentPublishV1=parse(&request.payload).map_err(known)?;
            serialize(store.personal_content_publish(&principal,&admission,&value,now).map_err(conversation_failure)?)?
        }
        "pdi.content_receipt_v1"=>{
            #[derive(Deserialize)] #[serde(deny_unknown_fields)]
            struct ContentReceipt {mutation_id:String,request_fingerprint:String}
            let value:ContentReceipt=parse(&request.payload).map_err(known)?;
            serialize_relay_read(store.personal_content_receipt(&principal,&admission,&value.mutation_id,&value.request_fingerprint,now).map_err(conversation_read_failure)?)?
        }
        "pdi.live_poll" => { let value:LivePoll=parse(&request.payload).map_err(known)?;
            serialize(store.personal_live_poll(&principal,&admission,&value.conversation_id,&value.epoch,now)
                .map_err(conversation_failure)?)? }
        "pdi.session_list" => { let value: yichen_contracts::ConversationSessionListRequestV1 = parse(&request.payload).map_err(known)?;
            serialize(store.personal_session_list(&principal, &admission, &value, now).map_err(conversation_failure)?)? }
        "pdi.session_create" => { let value: yichen_contracts::ConversationSessionCreateRequestV1 = parse(&request.payload).map_err(known)?;
            let result = store.personal_session_create(&principal, &admission, &value, now).map_err(conversation_failure)?;
            origin = Some(result.origin);
            serialize(result.receipt)? }
        "pdi.session_rename" => { let value: yichen_contracts::ConversationSessionRenameRequestV1 = parse(&request.payload).map_err(known)?;
            let result = store.personal_session_rename(&principal, &admission, &value, now).map_err(conversation_failure)?;
            origin = Some(result.origin);
            serialize(result.receipt)? }
        "pdi.session_close" => { let value: yichen_contracts::ConversationSessionCloseRequestV1 = parse(&request.payload).map_err(known)?;
            let result = store.personal_session_close(&principal, &admission, &value, now).map_err(conversation_failure)?;
            origin = Some(result.origin);
            serialize(result.receipt)? }
        "pdi.participants" => { let page: Page = parse(&request.payload).map_err(known)?;
            serialize(store.personal_participants(&principal, &admission, page.cursor.as_deref(), page.limit, now)
                .map_err(conversation_failure)?)? }
        "pdi.groups" => { let page: Page = parse(&request.payload).map_err(known)?;
            serialize(store.personal_groups(&principal, &admission, page.cursor.as_deref(), page.limit, now)
                .map_err(conversation_failure)?)? }
        "pdi.group_members" => { let page: History = parse(&request.payload).map_err(known)?;
            serialize(store.personal_group_members(&principal, &admission, &page.conversation_id,
                page.cursor.as_deref(), page.limit, now).map_err(conversation_failure)?)? }
        "pdi.group_create" => { let value: PersonalConversationGroupCreate = parse(&request.payload).map_err(known)?;
            serialize(store.personal_create_group(&principal, &admission, &value, now).map_err(conversation_failure)?)? }
        "pdi.group_dissolve" => { let value: PersonalConversationGroupDissolve = parse(&request.payload).map_err(known)?;
            serialize(store.personal_dissolve_group(&principal, &admission, &value,
                PersonalConversationGroupAuthority::Creator, now).map_err(conversation_failure)?)? }
        "pdi.group_receipt" => { let value: GroupReceipt = parse(&request.payload).map_err(known)?;
            serialize(store.personal_group_receipt(&principal, &admission, &value.mutation_id,
                value.expected_request_fingerprint.as_deref(), now).map_err(conversation_failure)?)? }
        "pdi.publish" => { let value: PersonalConversationPublish = parse(&request.payload).map_err(known)?;
            serialize(store.personal_publish(&principal, &admission, &value, now).map_err(conversation_failure)?)? }
        "pdi.receipt" => { let value: Receipt = parse(&request.payload).map_err(known)?;
            serialize(store.personal_receipt(&principal, &admission, &value.mutation_id, now).map_err(conversation_failure)?)? }
        "pdi.profile_publish" => {
            if request.payload.get("avatar_data_url").is_none() {
                return Err(known("workspace.invalid_request"));
            }
            let value: PersonalConversationProfilePublish = parse(&request.payload).map_err(known)?;
            let expected = hex(&Sha256::digest(format!("profile:{}:{}", authority.device_id(), value.revision).as_bytes()));
            if request.idempotency.as_ref().is_none_or(|idempotency| idempotency.key != expected[..32]) {
                return Err(known("remote.idempotency_binding_invalid"));
            }
            let registered=store.personal_profile_publish(&principal, &admission, &value, now).map_err(conversation_failure)?;
            // The profile is already durable. Placement recovery must never
            // turn that accepted result into a no-effect failure or replay it.
            if let Err(code)=crate::personal_pixel_room::initialize_personal_source_position(app,&context.host_scope,&authority,&registered,now){
                crate::interconnect_debug::record("pixel_room.personal_source_initialize",Some(code),0,None,None);
            }
            serialize(registered)?
        }
        "pdi.profile" => { let value: Profile = parse(&request.payload).map_err(known)?;
            serialize(store.personal_profile(&principal, &admission, &value.actor_id, &value.source_device_id,
                &value.source_workspace_id, value.revision.as_deref(), now).map_err(conversation_failure)?)? }
        "pdi.pull" => { let value: Page = parse(&request.payload).map_err(known)?;
            serialize(store.personal_pull(&principal, &admission, value.cursor.as_deref(), value.limit, now).map_err(conversation_failure)?)? }
        "pdi.event_source" => { let value: EventSource = parse(&request.payload).map_err(known)?;
            serialize(store.personal_issued_event_source(&principal, &admission, &value.event_id, now)
                .map_err(conversation_failure)?)? }
        "pdi.ack" => { let value: Ack = parse(&request.payload).map_err(known)?;
            serialize(store.personal_ack(&principal, &admission, &value.event_ids, now).map_err(conversation_failure)?)? }
        "pdi.ai_publish" => { let value: PersonalConversationAiPublish = parse(&request.payload).map_err(known)?;
            serialize(store.personal_ai_publish(&principal, &admission, &value, now).map_err(conversation_failure)?)? }
        "pdi.ai_receipt" => { let value: AiReceipt = parse(&request.payload).map_err(known)?;
            serialize(store.personal_ai_receipt(&principal, &admission, &value.publication_id, now).map_err(conversation_failure)?)? }
        "pdi.start_accepting" | "pdi.stop_accepting" => {
            let value: StopAccepting = parse(&request.payload).map_err(known)?;
            if value.accepting != (request.operation == "pdi.start_accepting") {
                return Err(known("workspace.invalid_request"));
            }
            serialize(store.personal_set_accepting(&principal, &admission, value.accepting, now).map_err(conversation_failure)?)?
        }
        _ => return Err(known("remote.unsupported_operation")),
    }
    };
    // Expiry refresh is observability/session housekeeping after a durable
    // result. A racing logout never rewrites an accepted mutation as no-effect.
    refresh_session_after_result(context,session_id,&snapshot,now);
    Ok((data, origin))
}

fn refresh_session_after_result(context:&PeerHostContext,session_id:&str,snapshot:&PeerSession,now:u64) {
    if let Ok(mut sessions) = context.sessions.lock()
        && let Some(current) = sessions.get_mut(session_id)
        && current.binding == snapshot.binding && current.expires_at_unix_ms == snapshot.expires_at_unix_ms {
        current.idle_expires_at_unix_ms = now.saturating_add(PDI_CLIENT_SESSION_IDLE_MS).min(current.expires_at_unix_ms);
    }
}

fn serialize(value: impl Serialize) -> Result<Value, (&'static str, bool)> {
    serde_json::to_value(value).map_err(|_| ("workspace.outcome_unknown", true))
}

fn conversation_principal(context:&PeerHostContext,authority:&AuthenticatedPersonalAuthority)
    -> Result<PersonalConversationPrincipal,(&'static str,bool)> {
    let host=PersonalConversationHostBinding::from_native_profile(context.host_scope.native.owner_person_id.clone(),
        context.host_scope.native.device_id.clone(),context.host_scope.native.personal_workspace_id.clone(),
        context.host_scope.profile.workspace_database_key().to_owned()).map_err(conversation_failure)?;
    PersonalConversationPrincipal::from_native_authority(host,authority.person_id().to_owned(),authority.device_id().to_owned(),
        authority.source_workspace_id().to_owned(),crate::auth::native_device_principal_id(authority.person_id(),authority.device_id())
            .map_err(|code|(code,false))?,context.host_scope.epoch.clone(),authority.trust_generation()).map_err(conversation_failure)
}

fn relay_store<'a>(scope:&PdiRelayScopeV1,context:&PeerHostContext,personal:&'a PostgresConversationStore,
    server:Option<&'a NativePdiServerOwner>) -> Result<(&'a PostgresConversationStore,Option<&'a PdiConversationServerBinding>),(&'static str,bool)> {
    scope.validate().map_err(|_|("workspace.invalid_request",false))?;
    match scope {
        PdiRelayScopeV1::Personal {workspace_id} if workspace_id==&context.workspace_id => Ok((personal,None)),
        PdiRelayScopeV1::Server {..} => server.filter(|server| server.binding.scope()==*scope)
            .map(|server| (server.store.as_ref(),Some(&server.binding))).ok_or(("workspace.source_mismatch",false)),
        _ => Err(("workspace.source_mismatch",false)),
    }
}

fn serialize_relay_read(value:impl Serialize) -> Result<Value,(&'static str,bool)> {
    serde_json::to_value(value).map_err(|_|("workspace.business_unavailable",false))
}

fn conversation_read_failure(error:ServerConversationError) -> (&'static str,bool) {
    if error.kind()==ServerConversationErrorKind::OutcomeUnknown {("workspace.business_unavailable",false)}
    else {conversation_failure(error)}
}

fn unavailable_scope(scope:Option<PdiRelayScopeV1>,code:&str)->PdiRelayScopeStatusV1{
    let code=match code {"workspace.source_mismatch"|"workspace.access_denied"|"workspace.legacy_settlement_required"=>code,
        _=>"workspace.business_unavailable"};
    PdiRelayScopeStatusV1 {state:PdiRelayScopeStateV1::Unavailable,scope,code:Some(code.into())}
}

fn observed_scope(scope:PdiRelayScopeV1,result:Result<bool,(&'static str,bool)>)->PdiRelayScopeStatusV1{
    match result {
        Ok(eligible)=>PdiRelayScopeStatusV1 {state:if eligible {PdiRelayScopeStateV1::Eligible}else{PdiRelayScopeStateV1::Disabled},scope:Some(scope),code:None},
        Err((code,_))=>unavailable_scope(Some(scope),code),
    }
}

fn server_relay_status(context:&PeerHostContext,app:&AppHandle,principal:&PersonalConversationPrincipal,
    admission:&NativeConversationAdmission<'_>,now:u64)->PdiRelayScopeStatusV1{
    let owner=match current_server_owner(app,&context.host_scope,false){
        Ok(Some(owner))=>owner,
        Ok(None)=>return PdiRelayScopeStatusV1 {state:PdiRelayScopeStateV1::Absent,scope:None,code:None},
        Err(code)=>return unavailable_scope(None,code),
    };
    let scope=owner.binding.scope();
    match context.pdi_presence.server_relay_failure(principal){
        Ok(Some(failure))=>return unavailable_scope(Some(scope),failure.code.as_deref().unwrap_or("workspace.business_unavailable")),
        Err(code)=>return unavailable_scope(Some(scope),code),
        Ok(None)=>{},
    }
    let legacy=owner.store.pdi_v3_with_legacy_settled(principal,admission,&scope,Some(&owner.binding),now,||Ok::<_,()>(()))
        .map(|_|()).map_err(conversation_read_failure);
    if let Err((code,_))=legacy{return unavailable_scope(Some(scope),code);}
    observed_scope(scope.clone(),owner.store.pdi_v3_scope_eligible(principal,admission,&scope,Some(&owner.binding),now)
        .map_err(conversation_read_failure))
}

fn dispatch_v3_relay(request:&RemoteRequestEnvelope<Value>,context:&PeerHostContext,app:&AppHandle,
    principal:&PersonalConversationPrincipal,admission:&NativeConversationAdmission<'_>,personal:&PostgresConversationStore,now:u64)
    -> Result<Option<Value>,(&'static str,bool)> {
    let known=|code|(code,false);
    if !matches!(request.operation.as_str(),"pdi.relay_scopes"|"pdi.scope_status"|"pdi.pull"|"pdi.event_source"|"pdi.ack"
        |"pdi.content_event_source_v1"|"pdi.ai_publish"|"pdi.content_ai_publish_v1"|"pdi.ai_receipt"|"pdi.start_accepting"|"pdi.stop_accepting") {return Ok(None);}
    let needs_server=request.payload.pointer("/scope/kind").and_then(Value::as_str)==Some("server")
        || request.payload.pointer("/delivery/scope/kind").and_then(Value::as_str)==Some("server")
        || request.payload.get("deliveries").and_then(Value::as_array).is_some_and(|deliveries|
            deliveries.iter().any(|delivery|delivery.pointer("/scope/kind").and_then(Value::as_str)==Some("server")));
    // Do not unwrap an optional Server failure until a Server batch is reached.
    let server=if needs_server && request.operation != "pdi.ack" {
        current_server_owner(app,&context.host_scope,false)
    } else {Ok(None)};
    let data=match request.operation.as_str() {
        "pdi.relay_scopes" => {
            let _:PdiRelayScopesRequestV1=parse(&request.payload).map_err(known)?;
            let personal_scope=PdiRelayScopeV1::Personal {workspace_id:context.workspace_id.clone()};
            let mut scopes=Vec::new();
            if personal.pdi_v3_scope_eligible(principal,admission,&personal_scope,None,now).map_err(conversation_read_failure)? {scopes.push(personal_scope);}
            let status=server_relay_status(context,app,principal,admission,now);
            if status.state==PdiRelayScopeStateV1::Eligible {scopes.extend(status.scope);}
            let snapshot=PdiRelayScopesV1 {version:1,host_source_ref:PdiHostSourceRefV1 {
                person_id:context.host_scope.native.owner_person_id.clone(),device_id:context.host_device_id.clone(),source_workspace_id:context.workspace_id.clone()},
                target_source_ref:PdiSoftwareSourceRefV1 {person_id:principal.person_id().to_owned(),device_id:principal.device_id().to_owned(),
                    source_workspace_id:principal.source_workspace_id().to_owned(),software_id:"beichen".into()},scopes};
            snapshot.validate().map_err(|_|known("workspace.business_unavailable"))?;
            serialize_relay_read(snapshot)?
        }
        "pdi.scope_status"=>{
            let _:PdiRelayScopeStatusRequestV1=parse(&request.payload).map_err(known)?;
            let scope=PdiRelayScopeV1::Personal {workspace_id:context.workspace_id.clone()};
            let snapshot=PdiRelayScopeStatusSnapshotV1 {version:1,host_source_ref:host_source_ref(&context.host_scope),
                target_source_ref:PdiSoftwareSourceRefV1 {person_id:principal.person_id().into(),device_id:principal.device_id().into(),
                    source_workspace_id:principal.source_workspace_id().into(),software_id:"beichen".into()},
                personal:observed_scope(scope.clone(),personal.pdi_v3_scope_eligible(principal,admission,&scope,None,now).map_err(conversation_read_failure)),
                server:server_relay_status(context,app,principal,admission,now)};
            snapshot.validate().map_err(|_|known("workspace.business_unavailable"))?;
            serialize_relay_read(snapshot)?
        }
        "pdi.pull" => {
            let value:PdiRelayPullV3=parse(&request.payload).map_err(known)?;
            value.validate().map_err(|_|known("workspace.invalid_request"))?;
            let (store,binding)=relay_store(&value.scope,context,personal,server.as_ref().map_err(|code|known(*code))?.as_ref())?;
            serialize_relay_read(store.pdi_v3_pull(principal,admission,&value,binding,now).map_err(conversation_read_failure)?)?
        }
        "pdi.event_source" => {
            let value:PdiRelayEventSourceRequestV3=parse(&request.payload).map_err(known)?;
            let (store,binding)=relay_store(&value.delivery.scope,context,personal,server.as_ref().map_err(|code|known(*code))?.as_ref())?;
            serialize_relay_read(store.pdi_v3_event_source(principal,admission,&value.delivery,binding,now).map_err(conversation_read_failure)?)?
        }
        "pdi.content_event_source_v1"=>{
            let value:PdiRelayEventSourceRequestV3=parse(&request.payload).map_err(known)?;
            let (store,binding)=relay_store(&value.delivery.scope,context,personal,server.as_ref().map_err(|code|known(*code))?.as_ref())?;
            serialize_relay_read(store.pdi_v3_content_event_source(principal,admission,&value.delivery,binding,now).map_err(conversation_read_failure)?)?
        }
        "pdi.ack" => {
            let value:PdiRelayAckV3=parse(&request.payload).map_err(known)?;
            value.validate().map_err(|_|known("workspace.invalid_request"))?;
            let mut groups:Vec<PdiRelayAckV3>=Vec::new();
            for delivery in value.deliveries {
                if let Some(group)=groups.iter_mut().find(|group|group.deliveries[0].scope==delivery.scope) {group.deliveries.push(delivery);}
                else {groups.push(PdiRelayAckV3 {deliveries:vec![delivery]});}
            }
            groups.sort_by_key(|group|matches!(&group.deliveries[0].scope,PdiRelayScopeV1::Server {..}));
            let mut confirmed=Vec::new();
            for group in groups {
                let group_server=if matches!(&group.deliveries[0].scope,PdiRelayScopeV1::Server {..}) {
                    current_server_owner(app,&context.host_scope,false)
                        .map_err(|code|(code,!confirmed.is_empty()))?
                }else{None};
                let (store,binding)=relay_store(&group.deliveries[0].scope,context,personal,group_server.as_ref())
                    .map_err(|(code,unknown)|(code,unknown||!confirmed.is_empty()))?;
                let result=store.pdi_v3_ack(principal,admission,&group,binding,now).map_err(|error| {
                    let (code,unknown)=conversation_failure(error); (code,unknown||!confirmed.is_empty())
                })?;
                confirmed.extend(result.acknowledged_deliveries);
            }
            serialize(yichen_contracts::PdiRelayAcknowledgedV3 {acknowledged_deliveries:confirmed})?
        }
        "pdi.ai_publish" => {
            let value:PdiRelayAiPublishV3=parse(&request.payload).map_err(known)?;
            value.validate().map_err(|_|known("workspace.invalid_request"))?;
            let (store,binding)=relay_store(&value.delivery.scope,context,personal,server.as_ref().map_err(|code|known(*code))?.as_ref())?;
            serialize(store.pdi_v3_ai_publish(principal,admission,&value,binding,now).map_err(conversation_failure)?)?
        }
        "pdi.content_ai_publish_v1"=>{
            let value:PdiRelayAiPublishV3=parse(&request.payload).map_err(known)?;
            value.validate().map_err(|_|known("workspace.invalid_request"))?;
            let (store,binding)=relay_store(&value.delivery.scope,context,personal,server.as_ref().map_err(|code|known(*code))?.as_ref())?;
            serialize(store.pdi_v3_ai_publish_content(principal,admission,&value,binding,now).map_err(conversation_failure)?)?
        }
        "pdi.ai_receipt" => {
            let value:PdiRelayAiReceiptRequestV3=parse(&request.payload).map_err(known)?;
            let (store,binding)=relay_store(&value.delivery.scope,context,personal,server.as_ref().map_err(|code|known(*code))?.as_ref())?;
            serialize_relay_read(store.pdi_v3_ai_receipt(principal,admission,&value.publication_id,&value.delivery,binding,now)
                .map_err(conversation_read_failure)?)?
        }
        "pdi.start_accepting"|"pdi.stop_accepting" => {
            let value:StopAccepting=parse(&request.payload).map_err(known)?;
            if value.accepting!=(request.operation=="pdi.start_accepting") {return Err(known("workspace.invalid_request"));}
            let result=personal.personal_set_accepting(principal,admission,value.accepting,now).map_err(conversation_failure)?;
            let mut verified_scope=None;
            let server_result=(||{
                let Some(server)=current_server_owner(app,&context.host_scope,value.accepting).map_err(known)? else{return Ok(());};
                verified_scope=Some(server.binding.scope());
                if value.accepting {
                    server.store.pdi_v3_with_legacy_settled(principal,admission,&server.binding.scope(),Some(&server.binding),now,||Ok::<_,()>(()))
                        .map(|_|()).map_err(conversation_failure)?;
                }
                let profile=if value.accepting {Some(personal.pdi_v3_source_profile(principal,admission,now).map_err(conversation_failure)?)}else{None};
                server.store.pdi_v3_set_accepting(principal,admission,&server.binding.scope(),Some(&server.binding),profile.as_ref(),value.accepting,now)
                    .map_err(conversation_failure)?;
                Ok(())
            })();
            context.pdi_presence.record_server_relay_result(principal,verified_scope,server_result);
            serialize(result)?
        }
        _=>unreachable!(),
    };
    Ok(Some(data))
}

fn conversation_failure(error: ServerConversationError) -> (&'static str, bool) {
    match error.kind() {
        ServerConversationErrorKind::OutcomeUnknown => ("workspace.outcome_unknown", true),
        ServerConversationErrorKind::AccessDenied | ServerConversationErrorKind::StalePolicy => ("workspace.access_denied", false),
        ServerConversationErrorKind::InvalidInput => ("workspace.invalid_request", false),
        ServerConversationErrorKind::IdempotencyConflict => ("workspace.idempotency_conflict", false),
        ServerConversationErrorKind::NotFound => ("workspace.not_found", false),
        ServerConversationErrorKind::SessionClosed => ("conversation.session_closed", false),
        ServerConversationErrorKind::SessionRevisionConflict => ("conversation.session_revision_conflict", false),
        ServerConversationErrorKind::TargetOffline => ("conversation.target_offline", false),
        ServerConversationErrorKind::FilesTargetUnsupported => ("conversation.files_target_unsupported", false),
        ServerConversationErrorKind::LegacySettlementRequired => (PDI_LEGACY_SETTLEMENT_REQUIRED,false),
        _ => ("workspace.business_unavailable", false),
    }
}

fn conversation_store(context: &PeerHostContext, stop: &AtomicBool) -> Result<Arc<PostgresConversationStore>, &'static str> {
    check_host_scope(context, stop)?;
    if let Some(store) = context.pdi_conversation.lock().map_err(|_| "workspace.business_unavailable")?.clone() { return Ok(store); }
    let app = context.app_handle.as_ref().ok_or("personal.link_runtime_unavailable")?;
    let client = app.state::<DesktopPostgresState>().connect_local_conversation_owner_for_scope(&context.host_scope)?;
    check_host_scope(context, stop)?;
    let store = Arc::new(PostgresConversationStore::new(client)
        .with_direct_ai_availability(direct_ai_availability(app.clone(),context.host_scope.clone())));
    let selected = {
        let mut current = context.pdi_conversation.lock().map_err(|_| "workspace.business_unavailable")?;
        current.get_or_insert_with(|| store.clone()).clone()
    };
    Ok(selected)
}

pub(super) fn appearance_request_budget() -> yichen_interconnect::RemoteAdmissionBudget {
    let mut limits = yichen_interconnect::RemoteAdmissionLimits::default();
    // A complete 512-asset publish uses six control requests per asset, plus
    // bounded manifest metadata. Keep byte, frame and concurrency limits intact.
    limits.session.requests = 4_096;
    limits.device.requests = 8_192;
    limits.global.requests = 40_960;
    yichen_interconnect::RemoteAdmissionBudget::new(limits)
        .expect("fixed bounded appearance admission limits")
}

pub(super) fn request_budget(
    context: &PeerHostContext, request: &RemoteWireRequest, ip: std::net::IpAddr, bytes: usize,
) -> Result<(Option<yichen_interconnect::RemoteHandshakePermit>, Option<yichen_interconnect::RemoteRequestPermit>), &'static str> {
    let rate_limited = |_| "workspace.rate_limited";
    if let RemoteWireRequest::Session { request } = request
        && let RemoteRequestScope::Session { session_id } = &request.scope {
        let snapshot = context.sessions.lock().map_err(|_| "remote.session_unavailable")?
            .get(session_id).cloned();
        if let Some(snapshot) = snapshot {
            let budget = if super::personal_appearance::handles(&request.operation) {
                &context.pdi_appearance_budget
            } else {
                &context.pdi_budget
            };
            return budget.try_request(&snapshot.device_id, session_id, bytes, Instant::now())
                .map(|permit| (None, Some(permit))).map_err(rate_limited);
        }
    }
    context.pdi_budget.try_handshake(ip, Instant::now())
        .map(|permit| (Some(permit), None)).map_err(rate_limited)
}

pub(super) fn failure_for_request(request: &RemoteWireRequest, code: &'static str) -> RemoteWireResponse {
    if let RemoteWireRequest::Session { request } = request
        && (request.operation.starts_with("pdi.") || request.operation==yichen_interconnect::client::KEEPALIVE_OPERATION) {
        let RemoteWireResponse::Failure { mut error } = failure_response(code) else { unreachable!() };
        error.trace_id = request.trace.trace_id.clone();
        error.safe_params.insert("outcome_unknown".into(), SafeValue::Boolean(false));
        return RemoteWireResponse::Session { response: Box::new(RemoteResponseEnvelope {
            protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION, trace: request.trace.clone(),
            request_id: request.request_id.clone(), server_time_unix_ms: ipc::unix_time_ms().unwrap_or(1),
            outcome: RemoteResponseOutcome::Failed { error }, idempotency: None,
        }) };
    }
    failure_response(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pdi_scope_status_read_does_not_claim_fault_as_absent_or_disabled() {
        let personal=PdiRelayScopeV1::Personal {workspace_id:"personal".into()};
        let server=PdiRelayScopeV1::Server {server_id:"server".into(),workspace_id:"shared".into()};
        assert_eq!(observed_scope(personal.clone(),Ok(true)).state,PdiRelayScopeStateV1::Eligible);
        assert_eq!(observed_scope(server.clone(),Ok(false)).state,PdiRelayScopeStateV1::Disabled);
        for code in ["workspace.business_unavailable","workspace.source_mismatch","workspace.legacy_settlement_required"] {
            let fault=observed_scope(server.clone(),Err((code,false)));
            assert_eq!(fault.state,PdiRelayScopeStateV1::Unavailable);
            assert_eq!(fault.scope,Some(server.clone()));
            assert_eq!(fault.code.as_deref(),Some(code));
            assert_eq!(observed_scope(personal.clone(),Ok(true)).state,PdiRelayScopeStateV1::Eligible);
        }
        assert_eq!(unavailable_scope(None,"postgres.secret.internal").code.as_deref(),Some("workspace.business_unavailable"));
        let mut request=mutation("pdi.scope_status",json!({}),"{}");
        request.effect=RemoteRequestEffect::ReadOnly;request.idempotency=None;
        validate_business_request(&request).unwrap();
        request.payload=json!({"scope":{"kind":"server"}});
        assert!(validate_business_request(&request).is_err());
    }

    #[test]
    fn local_server_pdi_exposure_rejects_a_replaced_workspace_or_personal_target() {
        let scope = PdiRelayScopeV1::Server { server_id: "server".into(), workspace_id: "original".into() };
        assert_eq!(require_server_pdi_exposure_workspace(&scope, "original"), Ok(()));
        assert_eq!(require_server_pdi_exposure_workspace(&scope, "replacement"), Err("remote.request_context_changed"));
        assert_eq!(require_server_pdi_exposure_workspace(&PdiRelayScopeV1::Personal { workspace_id: "original".into() }, "original"), Err("remote.request_context_changed"));
    }

    fn mutation(operation: &str, payload: Value, stable: &str) -> RemoteRequestEnvelope<Value> {
        RemoteRequestEnvelope {
            protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
            trace: TraceContext::root("1".repeat(32), "2".repeat(16)).unwrap(),
            request_id: "3".repeat(32), workspace_id: "4".repeat(32),
            scope: RemoteRequestScope::Session { session_id: "5".repeat(32) },
            operation: operation.into(), effect: RemoteRequestEffect::Mutation,
            client_time_unix_ms: 1,
            idempotency: Some(IdempotencyContext::new(
                hex(&Sha256::digest(stable.as_bytes()))[..32].to_owned(),
                canonical_digest(&payload).unwrap(), operation,
            ).unwrap()), payload,
        }
    }

    #[test]
    fn pdi_mutations_bind_exact_operation_effect_payload_and_stable_id() {
        let original = mutation("pdi.publish", json!({"mutation_id":"stable-human-id", "body":"test"}), "stable-human-id");
        validate_business_request(&original).unwrap();
        let mut altered = original.clone(); altered.payload["body"] = json!("changed");
        assert!(validate_business_request(&altered).is_err());
        let mut altered = original.clone(); altered.effect = RemoteRequestEffect::ReadOnly;
        assert!(validate_business_request(&altered).is_err());
        let mut altered = original.clone(); altered.payload["mutation_id"] = json!("other-id");
        altered.idempotency.as_mut().unwrap().request_fingerprint = canonical_digest(&altered.payload).unwrap();
        assert!(validate_business_request(&altered).is_err());
        let mut altered = original; altered.operation = "pdi.unrecognized".into();
        assert!(validate_business_request(&altered).is_err());
    }

    #[test]
    fn pdi_host_versions_select_the_exact_original_or_v3_capability_pair() {
        assert_eq!(client_capabilities(PDI_CLIENT_VERSION).unwrap(), PDI_CLIENT_CAPABILITIES);
        assert_eq!(client_capabilities(PDI_CLIENT_V3_VERSION).unwrap(), PDI_CLIENT_V3_CAPABILITIES);
        assert_eq!(client_capabilities("pdi.client.v4"), Err("workspace.incompatible"));
        let mut request = mutation("pdi.relay_scopes", json!({}), "{}");
        request.effect = RemoteRequestEffect::ReadOnly;
        request.idempotency = None;
        validate_business_request(&request).unwrap();
        request.effect = RemoteRequestEffect::Mutation;
        assert!(validate_business_request(&request).is_err());
    }

    #[test]
    fn pdi_keepalive_roster_and_presentation_probe_are_empty_readonly_requests() {
        for operation in [yichen_interconnect::client::KEEPALIVE_OPERATION,"pdi.roster","pdi.presentation_capabilities_v1"] {
            let mut request=mutation(operation,json!({}),"{}");
            request.effect=RemoteRequestEffect::ReadOnly;
            request.idempotency=None;
            validate_business_request(&request).unwrap();
            let mut changed=request.clone(); changed.payload=json!({"source_workspace_id":"body-is-not-authority"});
            assert!(validate_business_request(&changed).is_err());
            let mut changed=request.clone(); changed.effect=RemoteRequestEffect::Mutation;
            assert!(validate_business_request(&changed).is_err());
            let mut changed=request; changed.idempotency=mutation(operation,json!({}),"{}").idempotency;
            assert!(validate_business_request(&changed).is_err());
        }
    }

    #[test]
    fn pdi_presentation_history_has_an_exact_readonly_request_shape() {
        let mut request = mutation("pdi.presentation_history_v1", json!({"conversation_id":"a".repeat(32),"cursor":null,"limit":40}), "0");
        assert!(validate_business_request(&request).is_err());
        request.effect = RemoteRequestEffect::ReadOnly;
        request.idempotency = None;
        validate_business_request(&request).unwrap();
        request.payload["workspace_id"] = json!("not-an-authority");
        assert!(validate_business_request(&request).is_err());
    }

    #[test]
    fn pdi_actual_contact_uses_monotonic_twenty_minutes_and_reads_do_not_renew() {
        let registry=PresenceRegistry::default();
        let start=Instant::now();
        registry.0.lock().unwrap().insert(("device".into(),"source".into()),SourcePresence {
            server_relay_failure:None,
            handshake_id:"1:proof".into(),accepted_online_until_unix_ms:2_101_000,source_now_unix_ms:1_000,
            deadline:start+Duration::from_millis(2_100_000),
            authenticated_contact:Some(AuthenticatedContact::refreshed(None,1_000,start).unwrap()),
        });
        let first=registry.connection("device","source",start).unwrap();
        assert!(serde_json::to_value(registry.get("device","source",1_000).unwrap()).unwrap()
            .get("authenticated_contact").is_none(),"actual contact must not change the legacy lease wire");
        let boundary=registry.connection("device","source",start+Duration::from_millis(PDI_AUTHENTICATED_CONTACT_GRACE_MS)).unwrap();
        assert_eq!(boundary.connection_state,PdiSourceConnectionStateV1::Connected);
        assert_eq!(first.last_authenticated_contact_at_unix_ms,boundary.last_authenticated_contact_at_unix_ms);
        assert_eq!(first.connected_until_unix_ms,boundary.connected_until_unix_ms);
        let expired=registry.connection("device","source",start+Duration::from_millis(PDI_AUTHENTICATED_CONTACT_GRACE_MS+1)).unwrap();
        assert_eq!(expired.connection_state,PdiSourceConnectionStateV1::Disconnected);
        assert_eq!(expired.connected_until_unix_ms,first.connected_until_unix_ms);
        assert!(registry.connection("different-device","source",start).is_none());
        let refreshed=AuthenticatedContact::refreshed(registry.0.lock().unwrap().get(&("device".into(),"source".into()))
            .unwrap().authenticated_contact.as_ref(),1,start+Duration::from_millis(2_000)).unwrap();
        assert_eq!(refreshed.observed_at_unix_ms,3_000,"wall-clock rollback cannot move source time backwards");
        registry.remove_device("device");
        assert!(registry.connection("device","source",start).is_none());
    }

    #[test]
    fn pdi_receive_intent_is_explicit_and_profile_upload_is_not_enable() {
        for (operation, accepting) in [("pdi.start_accepting", true), ("pdi.stop_accepting", false)] {
            let payload = json!({"accepting":accepting});
            let stable = serde_json::to_string(&canonical(&payload)).unwrap();
            validate_business_request(&mutation(operation, payload, &stable)).unwrap();
        }
        assert!(parse::<PersonalConversationProfilePublish>(&json!({"revision":"r1", "display_name":"AI",
            "avatar_data_url":null,"accepting":true})).is_err());
        assert!(parse::<StopAccepting>(&json!({"accepting":true,"device_id":"forged"})).is_err());
    }

    #[test]
    fn named_group_mutations_bind_full_payload_and_never_expose_host_management() {
        let payload = json!({"mutation_id":"group-intent", "display_name":"Synthetic group",
            "participants":[{"actor_kind":"human", "actor_id":"a".repeat(64),
                "source_device_id":"b".repeat(32), "source_workspace_id":"local"}]});
        let create = mutation("pdi.group_create", payload, "group-intent");
        validate_business_request(&create).unwrap();
        let mut changed = create.clone();
        changed.payload["participants"][0]["source_device_id"] = json!("c".repeat(32));
        assert!(validate_business_request(&changed).is_err());
        let mut changed = create.clone(); changed.operation = "pdi.group_dissolve".into();
        assert!(validate_business_request(&changed).is_err());
        let mut changed = create.clone(); changed.operation = "pdi.group_manage".into();
        assert!(validate_business_request(&changed).is_err());
        assert!(parse::<PersonalConversationGroupCreate>(&json!({"mutation_id":"g", "display_name":"g",
            "participants":[],"local_host":true})).is_err());
        assert!(parse::<GroupReceipt>(&json!({"mutation_id":"g", "expected_request_fingerprint":null,
            "principal":"forged"})).is_err());
        assert!(parse::<EventSource>(&json!({"event_id":"g","actor_id":"forged"})).is_err());
    }

    #[test]
    fn pdi_failure_keeps_trace_and_explicit_no_effect_metadata() {
        let request = mutation("pdi.stop_accepting", json!({"accepting":false}), "{\"accepting\":false}");
        let expected_trace = request.trace.clone();
        let expected_id = request.request_id.clone();
        let response = failure_for_request(&RemoteWireRequest::Session { request: Box::new(request) }, "workspace.rate_limited");
        response.validate().unwrap();
        let RemoteWireResponse::Session { response } = response else { panic!("session response required"); };
        assert_eq!(response.trace, expected_trace); assert_eq!(response.request_id, expected_id);
        let RemoteResponseOutcome::Failed { error } = response.outcome else { panic!("failure required"); };
        assert_eq!(error.safe_params.get("outcome_unknown"), Some(&SafeValue::Boolean(false)));
    }

    #[test]
    fn pdi_online_policy_rejects_unbounded_leases_and_does_not_use_directory_reads() {
        assert!(accept_online_ttl(999).is_err());
        assert_eq!(accept_online_ttl(2_100_000), Ok(2_100_000));
        assert!(accept_online_ttl(2_100_001).is_err());
        let presence = PresenceRegistry::default();
        let now = Instant::now();
        presence.0.lock().unwrap().insert(("device".into(), "workspace".into()), SourcePresence {
            server_relay_failure:None,
            handshake_id: "fresh-authentication".into(), accepted_online_until_unix_ms: 5_000,
            source_now_unix_ms: 1_000, deadline: now + Duration::from_secs(1),
            authenticated_contact:None,
        });
        let first = presence.get("device", "workspace", 1_500).unwrap();
        let later = presence.get("device", "workspace", 2_000).unwrap();
        assert_eq!(first.deadline, later.deadline);
        assert_eq!(first.accepted_online_until_unix_ms, later.accepted_online_until_unix_ms);
        assert!(presence.get("another", "workspace", 2_000).is_none());
        presence.remove_device("device");
        assert!(presence.get("device", "workspace", 2_000).is_none());
    }

    #[test]
    fn pdi_host_presence_is_projected_from_each_recipients_bilateral_lease() {
        let presence = PresenceRegistry::default();
        let insert = |device: &str, sequence: u64, ttl: u64| {
            presence.0.lock().unwrap().insert((device.into(), "local".into()), SourcePresence {
                server_relay_failure:None,
                handshake_id: format!("{sequence}:proof-{device}"),
                accepted_online_until_unix_ms: 1_000 + ttl, source_now_unix_ms: 1_000,
                deadline: Instant::now() + Duration::from_millis(ttl),
                authenticated_contact:None,
            });
        };
        let host = ("host", "host-workspace");
        insert("phone-a", 5, 2_100_000);
        insert("phone-b", 1, 720_000);
        let first = presence.project(host, host, ("phone-a", "local"), 1_100).unwrap();
        assert_eq!(first.handshake_id, "5:proof-phone-a");
        assert_eq!(first.accepted_online_until_unix_ms, 2_101_000);
        assert_eq!(presence.project(host, host, ("phone-b", "local"), 1_100).unwrap()
            .accepted_online_until_unix_ms, 721_000);
        insert("phone-b", 100, 720_000);
        let unchanged = presence.project(host, host, ("phone-a", "local"), 1_200).unwrap();
        assert_eq!(unchanged.handshake_id, first.handshake_id);
        assert_eq!(unchanged.deadline, first.deadline);
        insert("phone-a", 6, 2_100_000);
        assert_eq!(presence.project(host, host, ("phone-a", "local"), 1_300).unwrap()
            .handshake_id, "6:proof-phone-a");
        assert!(presence.project(("third-device", "local"), host, ("phone-a", "local"), 1_300).is_none());
        assert!(presence.get(host.0, host.1, 1_300).is_none(), "no cross-recipient host cache");
    }

    #[test]
    fn pdi_commit_admission_rechecks_session_deadlines_after_preparation() {
        assert!(session_is_live(100, 200, 99));
        assert!(!session_is_live(100, 200, 100));
        assert!(!session_is_live(200, 100, 100));
        assert!(!session_is_live(100, 200, 201));
    }

    #[test]
    fn pdi_commit_snapshot_rejects_expiration_removal_replacement_and_identity_drift() {
        let original = PeerSession {
            person_id: "person".into(), device_id: "device".into(), device_public_key: "key".into(),
            binding: PeerSessionBinding::LegacySameRoot, channel_identity_associated: false,
            idle_expires_at_unix_ms: 100, expires_at_unix_ms: 200,
        };
        assert!(session_matches_prepared_snapshot(Some(&original), &original, 99));
        assert!(!session_matches_prepared_snapshot(Some(&original), &original, 100));
        assert!(!session_matches_prepared_snapshot(None, &original, 99));
        let mut refreshed = original.clone();
        refreshed.idle_expires_at_unix_ms = 150;
        assert!(session_matches_prepared_snapshot(Some(&refreshed), &original, 149));
        for changed in [
            PeerSession { person_id: "other".into(), ..original.clone() },
            PeerSession { device_id: "other".into(), ..original.clone() },
            PeerSession { device_public_key: "other".into(), ..original.clone() },
            PeerSession { expires_at_unix_ms: 201, ..original.clone() },
            PeerSession { binding: PeerSessionBinding::PersonalDeviceLink {
                link_id: "link".into(), local_person_id: "p".into(), local_device_id: "d".into(),
                local_workspace_id: "w".into(),
            }, ..original.clone() },
        ] {
            assert!(!session_matches_prepared_snapshot(Some(&changed), &original, 99));
        }
    }
}
