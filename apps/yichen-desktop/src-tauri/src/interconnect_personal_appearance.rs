//! Personal appearance uses the existing PDI session map, native identity and
//! trust fences. Wire selectors and cache hits never establish authority.
use super::*;
use std::sync::Weak;
use serde::Deserialize;
use serde_json::json;
use crate::personal_device_trust_runtime::{AuthenticatedPersonalAuthority, PersonalSessionAuthorizationGuard,
    PreparedPersonalSessionAuthorization};
use yichen_contracts::{AuthenticatedTransferContext, PdiHostSourceRefV1, PdiSoftwareSourceRefV1,
    PersonalAppearanceTransferAsset, PersonalAppearanceTransferBinding, TransferActor, TransferCommitReceipt,
    TransferManagementRequest, UnifiedTransferDescriptor, UnifiedTransferIdentity, PDI_CLIENT_V3_VERSION};
use yichen_identity::PublicSigningKey;
use yichen_server::{PersonalConversationAdmission, PersonalConversationHostBinding, PersonalConversationPrincipal,
    ServerConversationError};
use yichen_transfer::core::{AuthorizationPoint, CoreError, TransferSource};
use yichen_transfer::CanonicalTransferWorkerLease;
use crate::pixel_ai_appearance_cache::{AppearanceCache, PersonalAppearanceManifest, PART_BYTES};
use super::transfer_host_runtime::{DesktopTransferHostState, NativePersonalAppearanceTransferAdmission,
    PersonalAppearanceNativeAuthority, PersonalAppearanceNativeHost, PersonalAppearanceTransferService};

const OPERATION: &str = "pdi.appearance.transfer";
const CAPABILITY: &str = "pdi.pixel_ai_appearance.v1";

pub(super) fn handles(operation: &str) -> bool {
    matches!(operation, OPERATION | "pdi.appearance.describe" | "pdi.appearance.manifest.read"
        | "pdi.appearance.own_probe" | "pdi.appearance.publish.part" | "pdi.appearance.publish.commit")
}

pub(super) fn validate_request(request: &RemoteRequestEnvelope<Value>) -> Result<(), &'static str> {
    request.validate().map_err(|_| "workspace.invalid_request")?;
    if request.operation == OPERATION {
        let action: TransferManagementRequest = serde_json::from_value(request.payload.clone()).map_err(|_| "transfer.invalid_request")?;
        action.validate().map_err(|_| "transfer.invalid_request")?;
        let (effect, key) = yichen_interconnect::client::transfer_effect_and_key(&action);
        if request.effect != effect { return Err("remote.capability_effect_mismatch"); }
        match key {
            Some(key) => {
                let idempotency = request.idempotency.as_ref().ok_or("remote.idempotency_required")?;
                let fingerprint = hex(&Sha256::digest(serde_json::to_vec(&request.payload).map_err(|_| "transfer.invalid_request")?));
                let key = yichen_contracts::transfer_operation_wire_key(key).map_err(|_| "remote.idempotency_invalid")?;
                if idempotency.scope != OPERATION || idempotency.key != key || idempotency.request_fingerprint != fingerprint {
                    return Err("remote.idempotency_binding_invalid");
                }
            }
            None if request.idempotency.is_some() => return Err("remote.idempotency_unexpected"),
            None => {},
        }
        return Ok(());
    }
    let mutation = matches!(request.operation.as_str(), "pdi.appearance.publish.part" | "pdi.appearance.publish.commit");
    if !handles(&request.operation) || (request.effect == RemoteRequestEffect::Mutation) != mutation {
        return Err("workspace.invalid_request");
    }
    if mutation {
        let idempotency = request.idempotency.as_ref().ok_or("remote.idempotency_required")?;
        let fingerprint = pdi::canonical_digest(&request.payload)?;
        let stable = serde_json::to_string(&canonical(&request.payload)).map_err(|_| "workspace.invalid_request")?;
        if idempotency.scope != request.operation || idempotency.request_fingerprint != fingerprint
            || idempotency.key != hex(&Sha256::digest(stable.as_bytes()))[..32] {
            return Err("remote.idempotency_binding_invalid");
        }
    } else if request.idempotency.is_some() { return Err("remote.idempotency_unexpected"); }
    Ok(())
}

fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(values) => Value::Object(values.iter().map(|(key,value)| (key.clone(),canonical(value)))
            .collect::<BTreeMap<_,_>>().into_iter().collect()),
        Value::Array(values) => Value::Array(values.iter().map(canonical).collect()),
        value => value.clone(),
    }
}

fn host_ref(context: &PeerHostContext) -> PdiHostSourceRefV1 {
    PdiHostSourceRefV1 { person_id: context.host_scope.native.owner_person_id.clone(), device_id: context.host_device_id.clone(),
        source_workspace_id: context.workspace_id.clone() }
}
fn host_source(context: &PeerHostContext) -> PdiSoftwareSourceRefV1 {
    PdiSoftwareSourceRefV1 { person_id: context.host_scope.native.owner_person_id.clone(), device_id: context.host_device_id.clone(),
        source_workspace_id: context.workspace_id.clone(), software_id: "beichen".into() }
}
fn original_context(context: &PeerHostContext) -> Result<Arc<PeerHostContext>, CoreError> {
    let app = context.app_handle.as_ref().ok_or(CoreError::Revoked)?;
    let runtime = app.state::<DesktopInterconnectState>();
    let selected = {
        let inner = runtime.inner.lock().map_err(|_| CoreError::StorageUnavailable)?;
        inner.personal.as_ref().map(|listener| listener.context.clone()).ok_or(CoreError::Revoked)?
    };
    if !std::ptr::eq(selected.as_ref(), context) || runtime.keepalive_stopped.load(Ordering::Acquire) {
        return Err(CoreError::Revoked);
    }
    Ok(selected)
}

fn service(context: &Arc<PeerHostContext>) -> Result<Arc<PersonalAppearanceTransferService>, CoreError> {
    let app = context.app_handle.as_ref().ok_or(CoreError::SourceUnavailable)?;
    let cache = Arc::new(crate::server_pixel_room_appearance::cache_for_profile(&context.host_scope.profile)
        .map_err(|_| CoreError::StorageUnavailable)?);
    let native = Arc::new(NativeAppearanceHost { context: Arc::downgrade(context), cache: cache.clone() });
    app.state::<DesktopTransferHostState>().for_personal_appearance(app, &context.host_scope, host_ref(context), cache, native)
}

pub(super) fn build_services(context: &Arc<PeerHostContext>, server_name: String, tls: Arc<yichen_interconnect::binary_data::BinaryServerTlsConfig>,
    listener_admission: Arc<ListenerAdmission>) -> Result<Arc<transfer_listener::ListenerTransferServices>, &'static str> {
    let transfer = service(context).map_err(error_code)?;
    let media = pdi::conversation_media::service_for_personal(context).map_err(super::transfer_host_runtime::control_error)?;
    let composition = super::transfer_host_runtime::ConversationMediaBinaryComposition::new(
        media,transfer.clone(),transfer.clone(),Some(transfer));
    let binary = yichen_interconnect::binary_data::BinaryDataServer::new_personal_appearance(host_ref(context), server_name, tls,
        composition.clone(), Some(composition.clone()), yichen_interconnect::binary_data::BinaryDataLimits::default())
        .and_then(|binary|binary.with_personal_conversation_media(host_ref(context),composition))
        .map_err(|_| "transfer.runtime_unavailable")?;
    transfer_listener::ListenerTransferServices::new(binary, listener_admission)
}

struct NativeAppearanceHost { context: Weak<PeerHostContext>, cache: Arc<AppearanceCache> }
struct NativeAppearanceAuthority {
    context: Weak<PeerHostContext>, session_id: String, snapshot: PeerSession,
    source: PdiSoftwareSourceRefV1, cache: Arc<AppearanceCache>,
}

impl NativeAppearanceHost {
    fn capture(&self, session_id: &str, source: PdiSoftwareSourceRefV1, now: u64)
        -> Result<(AuthenticatedTransferContext, Arc<NativeAppearanceAuthority>), CoreError> {
        let context = self.context.upgrade().ok_or(CoreError::Revoked)?;
        original_context(&context)?;
        source.validate().map_err(|_| CoreError::InvalidContract)?;
        let snapshot = context.sessions.lock().map_err(|_| CoreError::StorageUnavailable)?
            .get(session_id).cloned().ok_or(CoreError::Revoked)?;
        let PeerSessionBinding::PdiClient {authority,client_version,capabilities} = &snapshot.binding else {return Err(CoreError::AuthorizationDenied);};
        yichen_contracts::validate_pdi_client_capabilities_for_version(client_version,capabilities).map_err(|_| CoreError::AuthorizationDenied)?;
        if client_version != PDI_CLIENT_V3_VERSION || !capabilities.iter().any(|value| value==CAPABILITY)
            || now >= snapshot.idle_expires_at_unix_ms || now >= snapshot.expires_at_unix_ms
            || source.person_id != context.host_scope.native.owner_person_id { return Err(CoreError::Revoked); }
        let transfer_context = AuthenticatedTransferContext {
            source_id: PersonalAppearanceTransferBinding::source_namespace(&host_ref(&context), &source).map_err(|_| CoreError::InvalidContract)?,
            actor: TransferActor::TrustedDevice { owner_id:authority.person_id().to_owned(),device_id:authority.device_id().to_owned() },
            session_binding: session_id.into(), connection_epoch: authority.trust_generation(),
        };
        let captured = Arc::new(NativeAppearanceAuthority { context:self.context.clone(),session_id:session_id.into(),snapshot,
            source,cache:self.cache.clone() });
        captured.with_native(&transfer_context, || Ok(()))?;
        captured.authorize_source()?;
        Ok((transfer_context,captured))
    }
}

impl PersonalAppearanceNativeHost for NativeAppearanceHost {
    fn capture_for_task(&self, context: &AuthenticatedTransferContext, binding: &PersonalAppearanceTransferBinding)
        -> Result<Arc<NativePersonalAppearanceTransferAdmission>, CoreError> {
        let (current, authority) = self.capture(&context.session_binding, binding.source_ref.clone(), unix_now()?)?;
        if current != *context { return Err(CoreError::Revoked); }
        let host = self.context.upgrade().ok_or(CoreError::Revoked)?;
        let expires = authority.snapshot.idle_expires_at_unix_ms.min(authority.snapshot.expires_at_unix_ms);
        NativePersonalAppearanceTransferAdmission::from_native(current,host_ref(&host),binding.source_ref.clone(),expires,authority)
    }
}

impl NativeAppearanceAuthority {
    fn with_native<T>(&self, transfer: &AuthenticatedTransferContext, effect: impl FnOnce()->Result<T,CoreError>) -> Result<T,CoreError> {
        let context = self.context.upgrade().ok_or(CoreError::Revoked)?;
        original_context(&context)?;
        let PeerSessionBinding::PdiClient {authority,client_version,capabilities} = &self.snapshot.binding else {return Err(CoreError::Revoked);};
        if client_version != PDI_CLIENT_V3_VERSION || !capabilities.iter().any(|value| value==CAPABILITY)
            || transfer.source_id != PersonalAppearanceTransferBinding::source_namespace(&host_ref(&context), &self.source).map_err(|_| CoreError::InvalidContract)?
            || transfer.session_binding != self.session_id || transfer.connection_epoch != authority.trust_generation()
            || transfer.actor != (TransferActor::TrustedDevice {owner_id:authority.person_id().into(),device_id:authority.device_id().into()}) {
            return Err(CoreError::Revoked);
        }
        let app = context.app_handle.as_ref().ok_or(CoreError::Revoked)?;
        let identity = app.state::<DesktopIdentityState>();
        let prepared = context.trust.prepare_personal_session_authorization(authority).map_err(|_| CoreError::Revoked)?;
        let _native = identity.enter_interconnect_commit(&context.host_scope).map_err(|_| CoreError::Revoked)?;
        let _trust = context.trust.enter_authorized_personal_session(&prepared).map_err(|_| CoreError::Revoked)?;
        let sessions = context.sessions.lock().map_err(|_| CoreError::StorageUnavailable)?;
        let now = unix_now()?;
        if !sessions.get(&self.session_id).is_some_and(|current| current.binding==self.snapshot.binding
            && current.person_id==self.snapshot.person_id && current.device_id==self.snapshot.device_id
            && current.device_public_key==self.snapshot.device_public_key && current.expires_at_unix_ms==self.snapshot.expires_at_unix_ms
            && now<current.idle_expires_at_unix_ms && now<current.expires_at_unix_ms) {return Err(CoreError::Revoked);}
        effect()
    }

    fn transfer_context(&self) -> Result<AuthenticatedTransferContext,CoreError> {
        let context=self.context.upgrade().ok_or(CoreError::Revoked)?;
        let PeerSessionBinding::PdiClient {authority,..}=&self.snapshot.binding else {return Err(CoreError::Revoked);};
        Ok(AuthenticatedTransferContext {source_id:PersonalAppearanceTransferBinding::source_namespace(&host_ref(&context),&self.source)
            .map_err(|_|CoreError::InvalidContract)?, actor:TransferActor::TrustedDevice {owner_id:authority.person_id().into(),device_id:authority.device_id().into()},
            session_binding:self.session_id.clone(),connection_epoch:authority.trust_generation()})
    }

    fn own_source(&self) -> Result<PdiSoftwareSourceRefV1,CoreError> {
        let PeerSessionBinding::PdiClient {authority,..}=&self.snapshot.binding else {return Err(CoreError::Revoked);};
        Ok(PdiSoftwareSourceRefV1 {person_id:authority.person_id().into(),device_id:authority.device_id().into(),
            source_workspace_id:authority.source_workspace_id().into(),software_id:"beichen".into()})
    }

    fn authorize_source(&self) -> Result<(),CoreError> {
        let context=self.context.upgrade().ok_or(CoreError::Revoked)?;
        if self.source.person_id!=context.host_scope.native.owner_person_id {return Err(CoreError::AuthorizationDenied);}
        if self.source==self.own_source()? || self.source==host_source(&context) {return Ok(());}
        let PeerSessionBinding::PdiClient {authority,..}=&self.snapshot.binding else {return Err(CoreError::Revoked);};
        let app=context.app_handle.as_ref().ok_or(CoreError::Revoked)?;
        let identity=app.state::<DesktopIdentityState>();
        let prepared=context.trust.prepare_personal_session_authorization(authority).map_err(|_|CoreError::Revoked)?;
        let principal=personal_principal(&context,prepared.current_authority())?;
        let runtime=app.state::<DesktopInterconnectState>();
        let admission=DirectoryAdmission {identity:&identity,context:&context,prepared,session_id:&self.session_id,snapshot:&self.snapshot,
            principal:&principal,stop:&runtime.keepalive_stopped};
        let store=directory_store(&context)?;
        let now=unix_now()?;
        let mut cursor=None;
        // A bounded scan of the original authoritative directory, never cache.
        for _ in 0..64 {
            let page=store.personal_directory(&principal,&admission,cursor.as_deref(),64,now).map_err(|_|CoreError::AuthorizationDenied)?;
            if let Some(contact)=page.contacts.iter().find(|contact|contact.source_device_id==self.source.device_id
                && contact.source_workspace_id==self.source.source_workspace_id) {
                store.personal_profile(&principal,&admission,&contact.actor_id,&self.source.device_id,&self.source.source_workspace_id,
                    None,now).map_err(|_|CoreError::AuthorizationDenied)?;
                return Ok(());
            }
            cursor=page.next_cursor;
            if cursor.is_none(){break;}
        }
        Err(CoreError::AuthorizationDenied)
    }

    fn manifest(&self, version: Option<&str>) -> Result<PersonalAppearanceManifest,CoreError> {
        let context=self.context.upgrade().ok_or(CoreError::Revoked)?;
        if self.source==host_source(&context) {
            let selection=crate::personal_pixel_room::pixel_ai_appearance_for_profile(&context.host_scope.profile,&self.source.person_id)
                .map_err(|_|CoreError::SourceUnavailable)?;
            if version.is_some_and(|version|version!=selection.content_version){return Err(CoreError::Conflict);}
            let assets=selection.asset_ids().iter().map(|id|selection.describe_personal_transfer_asset(id)
                .map_err(|_|CoreError::SourceUnavailable)).collect::<Result<Vec<_>,_>>()?;
            let manifest=PersonalAppearanceManifest {source_ref:self.source.clone(),content_version:selection.content_version.clone(),
                character:selection.character.clone(),assets};
            manifest.validate().map_err(|_|CoreError::Integrity)?;
            return Ok(manifest);
        }
        match version {
            Some(version)=>self.cache.personal_manifest(&host_ref(&context),&self.source,version),
            None=>self.cache.active_personal_manifest(&host_ref(&context),&self.source)
                .and_then(|value|value.ok_or("remote.resource_not_found")),
        }.map_err(crate::server_pixel_room_appearance::transfer_source_error)
    }
}

impl PersonalAppearanceNativeAuthority for NativeAppearanceAuthority {
    fn current(&self,context:&AuthenticatedTransferContext,binding:&PersonalAppearanceTransferBinding,point:AuthorizationPoint)->Result<(),CoreError>{
        self.with_native(context,||Ok(()))?;
        self.authorize_source()?;
        let host=self.context.upgrade().ok_or(CoreError::Revoked)?;
        if binding.host_source_ref!=host_ref(&host)||binding.source_ref!=self.source {return Err(CoreError::AuthorizationDenied);}
        let manifest=if point==AuthorizationPoint::ReadSource {self.manifest(None)?}else{self.manifest(Some(&binding.content_version))?};
        if manifest.content_version!=binding.content_version||!manifest.assets.contains(&binding.asset){return Err(CoreError::Conflict);}
        Ok(())
    }
    fn asset(&self,source:&PdiSoftwareSourceRefV1,version:&str,asset:&str)->Result<PersonalAppearanceTransferAsset,CoreError>{
        if source!=&self.source{return Err(CoreError::AuthorizationDenied);}
        self.manifest(Some(version))?.assets.into_iter().find(|value|value.asset_id==asset).ok_or(CoreError::SourceUnavailable)
    }
    fn source(&self,binding:&PersonalAppearanceTransferBinding)->Result<Box<dyn TransferSource+Send>,CoreError>{
        self.current(&self.transfer_context()?,binding,AuthorizationPoint::ReadSource)?;
        let context=self.context.upgrade().ok_or(CoreError::Revoked)?;
        if self.source==host_source(&context){
            let selection=crate::personal_pixel_room::pixel_ai_appearance_for_profile(&context.host_scope.profile,&self.source.person_id)
                .map_err(|_|CoreError::SourceUnavailable)?;
            Ok(Box::new(crate::server_pixel_room_appearance::NativePersonalAppearanceTransferSource::new(selection,binding.clone())?))
        }else{self.cache.personal_blob_source(binding)}
    }
    fn current_device_key(&self,context:&AuthenticatedTransferContext)->Result<PublicSigningKey,CoreError>{
        self.with_native(context,||decode_identity_public_key(&self.snapshot.device_public_key).map_err(|_|CoreError::Integrity))
    }
    fn with_commit(&self,context:&AuthenticatedTransferContext,descriptor:&UnifiedTransferDescriptor,binding:&PersonalAppearanceTransferBinding,
        effect:&mut dyn FnMut()->Result<TransferCommitReceipt,CoreError>)->Result<TransferCommitReceipt,CoreError>{
        binding.validate_task(descriptor,&context.actor).map_err(|_|CoreError::AuthorizationDenied)?;
        self.current(context,binding,AuthorizationPoint::Commit)?;
        self.with_native(context,||effect())
    }
    fn with_task_effect(&self,context:&AuthenticatedTransferContext,binding:&PersonalAppearanceTransferBinding,
        point:AuthorizationPoint,effect:&mut dyn FnMut()->Result<(),CoreError>)->Result<(),CoreError>{
        self.current(context,binding,if point==AuthorizationPoint::Commit {AuthorizationPoint::ReadSource}else{point})?;
        self.with_native(context,||{
            if point!=AuthorizationPoint::Commit{return effect();}
            let host=self.context.upgrade().ok_or(CoreError::Revoked)?;
            if self.source==host_source(&host){
                crate::personal_pixel_room::with_pixel_ai_appearance_version(&host.host_scope.profile,&self.source.person_id,
                    &binding.content_version,||effect())
            }else{self.cache.with_personal_active_version(&host_ref(&host),&self.source,&binding.content_version,||effect())}
        })
    }
    fn worker_lease(&self,identity:&UnifiedTransferIdentity)->Result<CanonicalTransferWorkerLease,CoreError>{
        self.with_native(&self.transfer_context()?,||Ok(()))?;
        let context=self.context.upgrade().ok_or(CoreError::Revoked)?;
        let app=context.app_handle.as_ref().ok_or(CoreError::Revoked)?;
        let client=app.state::<DesktopPostgresState>().connect_local_conversation_owner_for_scope(&context.host_scope)
            .map_err(|_|CoreError::StorageUnavailable)?;
        CanonicalTransferWorkerLease::try_acquire(client,identity)?.ok_or(CoreError::Conflict)
    }
}

fn personal_principal(context:&PeerHostContext,authority:&AuthenticatedPersonalAuthority)->Result<PersonalConversationPrincipal,CoreError>{
    let host=PersonalConversationHostBinding::from_native_profile(context.host_scope.native.owner_person_id.clone(),
        context.host_scope.native.device_id.clone(),context.host_scope.native.personal_workspace_id.clone(),
        context.host_scope.profile.workspace_database_key().to_owned()).map_err(|_|CoreError::AuthorizationDenied)?;
    PersonalConversationPrincipal::from_native_authority(host,authority.person_id().into(),authority.device_id().into(),
        authority.source_workspace_id().into(),crate::auth::native_device_principal_id(authority.person_id(),authority.device_id())
            .map_err(|_|CoreError::AuthorizationDenied)?,context.host_scope.epoch.clone(),authority.trust_generation())
        .map_err(|_|CoreError::AuthorizationDenied)
}
struct DirectoryAdmission<'a>{identity:&'a DesktopIdentityState,context:&'a PeerHostContext,
    prepared:PreparedPersonalSessionAuthorization<'a>,session_id:&'a str,snapshot:&'a PeerSession,
    principal:&'a PersonalConversationPrincipal,stop:&'a AtomicBool}
impl PersonalConversationAdmission for DirectoryAdmission<'_>{
    type Guard<'a>=(crate::auth::NativeInterconnectCommitGuard<'a>,PersonalSessionAuthorizationGuard<'a>,
        std::sync::MutexGuard<'a,BTreeMap<String,PeerSession>>) where Self:'a;
    fn enter<'a>(&'a self,principal:&PersonalConversationPrincipal)->Result<Self::Guard<'a>,ServerConversationError>{
        let denied=ServerConversationError::native_admission_rejected;
        if principal!=self.principal||self.stop.load(Ordering::Acquire){return Err(denied());}
        let native=self.identity.enter_interconnect_commit(&self.context.host_scope).map_err(|_|denied())?;
        let trust=self.context.trust.enter_authorized_personal_session(&self.prepared).map_err(|_|denied())?;
        let sessions=self.context.sessions.lock().map_err(|_|denied())?;
        let now=unix_now().map_err(|_|denied())?;
        if !sessions.get(self.session_id).is_some_and(|value|value.binding==self.snapshot.binding
            &&value.person_id==self.snapshot.person_id&&value.device_id==self.snapshot.device_id
            &&now<value.idle_expires_at_unix_ms&&now<value.expires_at_unix_ms){return Err(denied());}
        Ok((native,trust,sessions))
    }
}
fn directory_store(context:&PeerHostContext)->Result<Arc<PostgresConversationStore>,CoreError>{
    if let Some(store)=context.pdi_conversation.lock().map_err(|_|CoreError::StorageUnavailable)?.clone(){return Ok(store);}
    let app=context.app_handle.as_ref().ok_or(CoreError::Revoked)?;
    let client=app.state::<DesktopPostgresState>().connect_local_conversation_owner_for_scope(&context.host_scope)
        .map_err(|_|CoreError::StorageUnavailable)?;
    let store=Arc::new(PostgresConversationStore::new(client));
    let mut slot=context.pdi_conversation.lock().map_err(|_|CoreError::StorageUnavailable)?;
    Ok(slot.get_or_insert(store).clone())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Describe {source_ref:PdiSoftwareSourceRefV1}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestRead {source_ref:PdiSoftwareSourceRefV1,content_version:String,byte_offset:usize,max_bytes:usize,known_version:Option<String>}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Version {content_version:String}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Commit {content_version:String,expected_version:Option<String>}

pub(super) fn dispatch(request:&RemoteRequestEnvelope<Value>,context:&PeerHostContext,stop:&AtomicBool,now:u64)
    ->Result<Value,(&'static str,bool)>{
    let snapshot=if let RemoteRequestScope::Session {session_id}=&request.scope {
        context.sessions.lock().ok().and_then(|sessions|sessions.get(session_id).cloned())
    }else{None};
    let result=dispatch_inner(request,context,stop,now);
    if result.is_ok() && let (Some(snapshot),RemoteRequestScope::Session {session_id})=(snapshot,&request.scope)
        && let Ok(mut sessions)=context.sessions.lock() && let Some(current)=sessions.get_mut(session_id)
        && current.binding==snapshot.binding && current.expires_at_unix_ms==snapshot.expires_at_unix_ms {
        current.idle_expires_at_unix_ms=now.saturating_add(yichen_contracts::PDI_CLIENT_SESSION_IDLE_MS).min(current.expires_at_unix_ms);
    }
    result
}

fn dispatch_inner(request:&RemoteRequestEnvelope<Value>,context:&PeerHostContext,stop:&AtomicBool,now:u64)
    ->Result<Value,(&'static str,bool)>{
    let known=|code|(code,false);
    validate_request(request).map_err(known)?;
    pdi::check_host_scope(context,stop).map_err(known)?;
    if request.workspace_id!=context.workspace_id{return Err(known("workspace.source_mismatch"));}
    let RemoteRequestScope::Session {session_id}=&request.scope else{return Err(known("remote.session_required"));};
    let original=original_context(context).map_err(|error|known(error_code(error)))?;
    let cache=Arc::new(crate::server_pixel_room_appearance::cache_for_profile(&context.host_scope.profile).map_err(known)?);
    let native=NativeAppearanceHost {context:Arc::downgrade(&original),cache};
    // Capture the original source first; non-enqueue selectors are resolved only
    // from the original native journal, never from a caller's source string.
    let snapshot=context.sessions.lock().map_err(|_|known("remote.session_unavailable"))?
        .get(session_id).cloned().ok_or(known("remote.session_expired"))?;
    let PeerSessionBinding::PdiClient {authority,..}=&snapshot.binding else{return Err(known("workspace.incompatible"));};
    let own=PdiSoftwareSourceRefV1 {person_id:authority.person_id().into(),device_id:authority.device_id().into(),
        source_workspace_id:authority.source_workspace_id().into(),software_id:"beichen".into()};
    if request.operation==OPERATION{
        let action:TransferManagementRequest=serde_json::from_value(request.payload.clone()).map_err(|_|known("transfer.invalid_request"))?;
        let transfer=service(&original).map_err(|error|known(error_code(error)))?;
        let source=transfer.source_for_action(&action,&own).map_err(|error|known(error_code(error)))?;
        let (transfer_context,authority)=native.capture(session_id,source.clone(),now).map_err(|error|known(error_code(error)))?;
        let expires=authority.snapshot.idle_expires_at_unix_ms.min(authority.snapshot.expires_at_unix_ms);
        let admission=NativePersonalAppearanceTransferAdmission::from_native(transfer_context,host_ref(context),source,expires,authority)
            .map_err(|error|known(error_code(error)))?;
        let response=transfer.manage(admission,action,now).map_err(|error|{let unknown=error==CoreError::EffectUncertain;(error_code(error),unknown)})?;
        return serde_json::to_value(response).map_err(|_|("transfer.effect_uncertain",true));
    }
    let source=match request.operation.as_str(){
        "pdi.appearance.describe"=>serde_json::from_value::<Describe>(request.payload.clone()).map_err(|_|known("workspace.invalid_request"))?.source_ref,
        "pdi.appearance.manifest.read"=>serde_json::from_value::<ManifestRead>(request.payload.clone()).map_err(|_|known("workspace.invalid_request"))?.source_ref,
        _=>own.clone(),
    };
    let (transfer_context,authority)=native.capture(session_id,source.clone(),now).map_err(|error|known(error_code(error)))?;
    match request.operation.as_str(){
        "pdi.appearance.describe"=>{
            let manifest=match authority.manifest(None){Ok(value)=>Some(value),Err(CoreError::SourceUnavailable)=>None,
                Err(error)=>return Err(known(error_code(error)))};
            let uploaded=if let Some(manifest)=&manifest {let key=PersonalAppearanceTransferBinding::source_namespace(&host_ref(context),&source)
                .map_err(|_|known("transfer.invalid_request"))?;
                authority.cache.uploaded_bytes(&key,&key,&manifest.content_version).map_err(known)?}else{0};
            describe_value(&source,manifest.as_ref(),uploaded).map_err(known)
        }
        "pdi.appearance.manifest.read"=>{
            let read:ManifestRead=serde_json::from_value(request.payload.clone()).map_err(|_|known("workspace.invalid_request"))?;
            let manifest=authority.manifest(Some(&read.content_version)).map_err(|error|known(error_code(error)))?;
            if authority.manifest(None).map_err(|error|known(error_code(error)))?.content_version!=read.content_version{
                return Err(known("transfer.conflict"));
            }
            manifest_read_value(&manifest,read.byte_offset,read.max_bytes,read.known_version.as_deref()).map_err(known)
        }
        "pdi.appearance.own_probe"=>{
            let probe:Version=serde_json::from_value(request.payload.clone()).map_err(|_|known("workspace.invalid_request"))?;
            yichen_contracts::validate_transfer_sha256(&probe.content_version).map_err(|_|known("workspace.invalid_request"))?;
            let active=match authority.manifest(None){Ok(value)=>Some(value),Err(CoreError::SourceUnavailable)=>None,
                Err(error)=>return Err(known(error_code(error)))};
            Ok(json!({"source_ref":own,"content_version":active.as_ref().map(|value|&value.content_version),
                "selection_revision":active.as_ref().map(|value|&value.content_version),"matches":active.is_some_and(|value|value.content_version==probe.content_version)}))
        }
        "pdi.appearance.publish.part"=>authority.with_native(&transfer_context,||{
            let mut response=authority.cache.publish_personal_manifest_part(&host_ref(context),&own,&request.payload)
                .map_err(crate::server_pixel_room_appearance::transfer_source_error)?;
            if response["complete"]==true{
                let version=response["content_version"].as_str().ok_or(CoreError::Integrity)?.to_owned();
                let manifest=authority.cache.personal_manifest(&host_ref(context),&own,&version)
                    .map_err(crate::server_pixel_room_appearance::transfer_source_error)?;
                let builtin=crate::personal_pixel_room::default_pixel_ai_appearance_for_profile(&context.host_scope.profile,&own.person_id)
                    .map_err(crate::server_pixel_room_appearance::transfer_source_error)?;
                for asset in &manifest.assets{
                    if let Some(bytes)=builtin.builtin_personal_asset_bytes(asset){
                        authority.cache.put_personal_builtin_blob(asset,&bytes).map_err(crate::server_pixel_room_appearance::transfer_source_error)?;
                    }
                }
                response["missing_asset_ids"]=json!(authority.cache.personal_missing_assets(&host_ref(context),&own,&version)
                    .map_err(crate::server_pixel_room_appearance::transfer_source_error)?);
            }
            Ok(response)
        }).map_err(|error|known(error_code(error))),
        "pdi.appearance.publish.commit"=>{
            let commit:Commit=serde_json::from_value(request.payload.clone()).map_err(|_|known("workspace.invalid_request"))?;
            authority.with_native(&transfer_context,||authority.cache.commit_personal_manifest(&host_ref(context),&own,&commit.content_version,
                commit.expected_version.as_deref()).map_err(|code|if code=="pixel_room.appearance_version_conflict"{CoreError::Conflict}else{CoreError::InvalidContract}))
                .map_err(|error|known(error_code(error)))
        }
        _=>Err(known("remote.unsupported_operation")),
    }
}
fn unix_now()->Result<u64,CoreError>{ipc::unix_time_ms().map_err(|_|CoreError::StorageUnavailable)}
fn error_code(error:CoreError)->&'static str {transfer_host_runtime::control_error(error)}

fn describe_value(source:&PdiSoftwareSourceRefV1,manifest:Option<&PersonalAppearanceManifest>,uploaded:u64)->Result<Value,&'static str>{
    match manifest {Some(manifest)=>manifest.describe(uploaded),None=>Ok(json!({"source_ref":source,"content_version":null,
        "selection_revision":null,"total_byte_length":0,"unique_uploaded_asset_bytes":uploaded}))}
}
fn manifest_read_value(manifest:&PersonalAppearanceManifest,offset:usize,max:usize,known:Option<&str>)->Result<Value,&'static str>{
    manifest.read_fragment(offset,max,known)
}

#[cfg(test)]
mod metadata_tests{
    use super::*;
    #[test]
    fn personal_metadata_producer_matches_frozen_utf8_float_and_cached_boundaries(){
        let vector:Value=serde_json::from_str(include_str!("../../../../crates/yichen-interconnect/tests/fixtures/personal_appearance_metadata_v1.json")).unwrap();
        let source:PdiSoftwareSourceRefV1=serde_json::from_value(vector["source_ref"].clone()).unwrap();
        let content:Value=serde_json::from_str(vector["content_encoded"].as_str().unwrap()).unwrap();
        let manifest=PersonalAppearanceManifest {source_ref:source.clone(),content_version:vector["content_version"].as_str().unwrap().into(),
            character:content["character"].clone(),assets:serde_json::from_value(content["assets"].clone()).unwrap()};
        manifest.validate().unwrap();assert_eq!(manifest.content_encoded().unwrap(),vector["content_encoded"]);
        assert_eq!(describe_value(&source,Some(&manifest),0).unwrap(),vector["describe"]);
        for item in vector["reads"].as_array().unwrap(){let request=&item["request"];
            assert_eq!(manifest_read_value(&manifest,request["byte_offset"].as_u64().unwrap() as usize,request["max_bytes"].as_u64().unwrap() as usize,
                request["known_version"].as_str()).unwrap(),item["response"]);
        }
        for request in vector["rejections"].as_array().unwrap(){
            assert!(manifest_read_value(&manifest,request["byte_offset"].as_u64().unwrap() as usize,request["max_bytes"].as_u64().unwrap() as usize,None).is_err());
        }
    }
    #[test]
    fn personal_large_legal_manifest_uses_small_describe_and_exact_utf8_parts(){
        let source=PdiSoftwareSourceRefV1 {person_id:"a".repeat(64),device_id:"b".repeat(32),source_workspace_id:"original-source".into(),software_id:"beichen".into()};
        let assets=(0..yichen_server::PIXEL_AI_APPEARANCE_MAX_ASSETS).map(|index|yichen_contracts::PersonalAppearanceTransferAsset {
            asset_id:format!("{index:032x}"),sha256:format!("{index:064x}"),byte_length:1,mime_type:"image/png".into()}).collect::<Vec<_>>();
        let images=assets.iter().map(|asset|json!({"kind":"asset","assetRef":asset.asset_id,"width":2,"height":2})).collect::<Vec<_>>();
        let mut character=json!({"id":"original-large-appearance","ownerId":source.person_id,"name":"Large source",
            "image":images[0],"legacyFrames":images,"extensionLabel":""});
        let base=serde_json::to_vec(&character).unwrap().len();
        // The original parser permits this retained presentation extension.
        // Fill the real character bound, not the larger manifest ceiling.
        character["extensionLabel"]=Value::String("\u{754c}".repeat((128*1024-base)/3));
        let version=yichen_server::compute_personal_pixel_ai_appearance_version(&character,&assets).unwrap();
        let manifest=PersonalAppearanceManifest {source_ref:source.clone(),content_version:version,character,assets};manifest.validate().unwrap();
        let encoded=manifest.content_encoded().unwrap();
        assert!(encoded.len()>yichen_contracts::REMOTE_CONTROL_MAX_PAYLOAD_BYTES);
        assert!(encoded.len()<crate::pixel_ai_appearance_cache::MANIFEST_MAX_BYTES);
        eprintln!("personal metadata fixture: content_bytes={} payload_limit={} frame_limit={} assets={} describe_calls=1 png_bytes=0 retries=0",
            encoded.len(),yichen_contracts::REMOTE_CONTROL_MAX_PAYLOAD_BYTES,yichen_contracts::REMOTE_CONTROL_MAX_FRAME_BYTES,manifest.assets.len());
        let description=describe_value(&source,Some(&manifest),0).unwrap();
        assert_eq!(description["total_byte_length"].as_u64(),Some(encoded.len() as u64));
        assert!(description.get("character").is_none()&&description.get("assets").is_none());
        assert!(serde_json::to_vec(&description).unwrap().len()<1024);
        let mut reassembled=String::new();
        while reassembled.len()<encoded.len(){
            let reply=manifest_read_value(&manifest,reassembled.len(),PART_BYTES,None).unwrap();
            let fragment=reply["fragment"].as_str().unwrap();assert!(!fragment.is_empty());
            assert_eq!(reply["byte_offset"].as_u64(),Some(reassembled.len() as u64));reassembled.push_str(fragment);
            assert_eq!(reply["next_byte_offset"].as_u64(),Some(reassembled.len() as u64));
            assert_eq!(reply["eof"],reassembled.len()==encoded.len());
            assert!(serde_json::to_vec(&reply).unwrap().len()<yichen_contracts::REMOTE_CONTROL_MAX_FRAME_BYTES);
        }
        assert_eq!(reassembled,encoded);
        let cached=manifest_read_value(&manifest,0,PART_BYTES,Some(&manifest.content_version)).unwrap();
        assert_eq!(cached["cached"],true);assert_eq!(cached["fragment"],"");
        let mut utf8_offset=encoded.find('\u{754c}').unwrap()+1;
        assert!(!encoded.is_char_boundary(utf8_offset));
        assert!(manifest_read_value(&manifest,utf8_offset,PART_BYTES,None).is_err());
        utf8_offset=encoded.len()+1;assert!(manifest_read_value(&manifest,utf8_offset,PART_BYTES,None).is_err());
    }
}
