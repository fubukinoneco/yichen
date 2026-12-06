//! Native adapters for the original conversation and transfer owners. No wire
//! selector is promoted into an identity, permission, path or destination.
use super::super::transfer_host_runtime::{
    ConversationMediaNativeAuthority, ConversationMediaNativeHost,
    ConversationMediaTransferService, DesktopTransferHostState,
};
use super::*;
use crate::beichen::DesktopBeichenState;
use serde_json::json;
use std::sync::Weak;
use yichen_contracts::{
    AuthenticatedTransferContext, ConversationMediaPublicationV1,
    ConversationMediaTransferBindingV1, TransferActor, TransferCommitReceipt,
    TransferManagementRequest, UnifiedTransferDescriptor,
};
use yichen_identity::PublicSigningKey;
use yichen_transfer::core::{AuthorizationPoint, CoreError};

const PDI_OPERATION: &str = "pdi.conversation_media.transfer";
pub(in crate::interconnect_runtime) const FRAMEWORK_OPERATION: &str =
    "framework.conversation_media.transfer";

#[derive(Clone)]
enum NativeFrameworkSource {
    Server,
    PersonalAi { event_id: String },
}

#[derive(Clone)]
enum MediaHost {
    Personal(Weak<PeerHostContext>),
    Server(
        Weak<ServerHostContext>,
        AppHandle,
        AuthenticatedInterconnectScope,
    ),
    LocalPersonal(AppHandle, AuthenticatedInterconnectScope),
    LocalServer(
        AppHandle,
        AuthenticatedInterconnectScope,
        yichen_contracts::ServerSessionEstablished,
        Arc<PostgresConversationStore>,
        Arc<yichen_server::PostgresSessionStore>,
    ),
    NativeFramework(
        AppHandle,
        AuthenticatedInterconnectScope,
        String,
        String,
        String,
        NativeFrameworkSource,
    ),
}
struct MediaAuthority {
    host: MediaHost,
    context: AuthenticatedTransferContext,
    expires: u64,
    peer: Option<PeerSession>,
}

fn now() -> Result<u64, CoreError> {
    ipc::unix_time_ms().map_err(|_| CoreError::StorageUnavailable)
}
fn error(_: impl std::fmt::Debug) -> CoreError {
    CoreError::AuthorizationDenied
}
fn host_ref(scope: &AuthenticatedInterconnectScope) -> PdiHostSourceRefV1 {
    super::host_source_ref(scope)
}
fn source(scope: &AuthenticatedInterconnectScope) -> PdiSoftwareSourceRefV1 {
    PdiSoftwareSourceRefV1 {
        person_id: scope.native.owner_person_id.clone(),
        device_id: scope.native.device_id.clone(),
        source_workspace_id: scope.native.personal_workspace_id.clone(),
        software_id: "beichen".into(),
    }
}
fn legacy_source(peer: &PeerSession) -> PdiSoftwareSourceRefV1 {
    PdiSoftwareSourceRefV1 {
        person_id: peer.person_id.clone(),
        device_id: peer.device_id.clone(),
        source_workspace_id: "legacy.framework".into(),
        software_id: "beichen".into(),
    }
}
fn peer_transfer(
    scope: &AuthenticatedInterconnectScope,
    session_id: &str,
    peer: &PeerSession,
    binding: &ConversationMediaTransferBindingV1,
) -> Result<AuthenticatedTransferContext, CoreError> {
    let peer_source = match &peer.binding {
        PeerSessionBinding::PdiClient { authority, .. } => super::sending_source_ref(authority),
        _ if matches!(
            binding,
            ConversationMediaTransferBindingV1::FrameworkDownload { .. }
        ) =>
        {
            legacy_source(peer)
        }
        _ => return Err(CoreError::AuthorizationDenied),
    };
    let generation = match &peer.binding {
        PeerSessionBinding::PdiClient { authority, .. } => authority.trust_generation(),
        _ => 1,
    };
    let context = AuthenticatedTransferContext {
        source_id: binding
            .source_namespace_for_binding(&host_ref(scope), &peer_source)
            .map_err(error)?,
        actor: TransferActor::TrustedDevice {
            owner_id: peer.person_id.clone(),
            device_id: peer.device_id.clone(),
        },
        session_binding: session_id.into(),
        connection_epoch: generation,
    };
    context.validate().map_err(error)?;
    Ok(context)
}
fn original_peer(context: &PeerHostContext) -> Result<Arc<PeerHostContext>, CoreError> {
    let app = context.app_handle.as_ref().ok_or(CoreError::Revoked)?;
    let runtime = app.state::<DesktopInterconnectState>();
    let selected = runtime
        .inner
        .lock()
        .map_err(|_| CoreError::StorageUnavailable)?
        .personal
        .as_ref()
        .map(|listener| listener.context.clone())
        .ok_or(CoreError::Revoked)?;
    if !std::ptr::eq(selected.as_ref(), context)
        || runtime.keepalive_stopped.load(Ordering::Acquire)
    {
        return Err(CoreError::Revoked);
    }
    Ok(selected)
}
pub(crate) fn service_for_personal(
    context: &Arc<PeerHostContext>,
) -> Result<Arc<ConversationMediaTransferService>, CoreError> {
    let app = context.app_handle.as_ref().ok_or(CoreError::Revoked)?;
    app.state::<DesktopTransferHostState>()
        .for_conversation_media(
            app,
            &context.host_scope,
            &format!("personal:{}", context.workspace_id),
            Arc::new(MediaHost::Personal(Arc::downgrade(context))),
        )
}
pub(crate) fn service_for_server(
    app: &AppHandle,
    context: &Arc<ServerHostContext>,
) -> Result<Arc<ConversationMediaTransferService>, CoreError> {
    let scope = context
        .authorization_scope
        .as_ref()
        .ok_or(CoreError::Revoked)?;
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(scope)
        .map_err(error)?;
    app.state::<DesktopTransferHostState>()
        .for_conversation_media(
            app,
            scope,
            &format!("server:{}", context.license.claims.workspace_id),
            Arc::new(MediaHost::Server(
                Arc::downgrade(context),
                app.clone(),
                scope.clone(),
            )),
        )
}
pub(in crate::interconnect_runtime) fn manage_server(
    context: &ServerHostContext,
    session: &yichen_contracts::ServerSessionEstablished,
    action: TransferManagementRequest,
    time: u64,
) -> Result<Option<yichen_contracts::TransferManagementResponse>, CoreError> {
    let app = context
        .authorization_app
        .as_ref()
        .ok_or(CoreError::Revoked)?;
    let runtime = app.state::<DesktopInterconnectState>();
    let active = runtime
        .inner
        .lock()
        .map_err(|_| CoreError::StorageUnavailable)?
        .server
        .as_ref()
        .map(|listener| listener.context.clone())
        .ok_or(CoreError::Revoked)?;
    if !std::ptr::eq(active.as_ref(), context) || runtime.keepalive_stopped.load(Ordering::Acquire)
    {
        return Err(CoreError::Revoked);
    }
    let scope = context
        .authorization_scope
        .as_ref()
        .ok_or(CoreError::Revoked)?;
    let transfer = crate::server_pixel_room_appearance::original_server_transfer_context(
        &scope.epoch,
        session,
    )?;
    service_for_server(app, &active)?.manage(transfer, action, time)
}
pub(crate) fn native_framework_service(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    workspace: &str,
    thread: &str,
    response: &str,
) -> Result<
    (
        Arc<ConversationMediaTransferService>,
        AuthenticatedTransferContext,
    ),
    CoreError,
> {
    native_framework_service_for(app, scope, workspace, thread, response, NativeFrameworkSource::Server)
}

pub(crate) fn native_personal_ai_service(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    thread: &str,
    response: &str,
    event: &str,
) -> Result<(Arc<ConversationMediaTransferService>, AuthenticatedTransferContext), CoreError> {
    native_framework_service_for(app, scope, &scope.native.personal_workspace_id, thread, response,
        NativeFrameworkSource::PersonalAi { event_id: event.into() })
}

fn native_framework_context(
    scope: &AuthenticatedInterconnectScope,
    workspace: &str,
    response: &str,
    source: &NativeFrameworkSource,
) -> Result<AuthenticatedTransferContext, CoreError> {
    let digest = match source {
        NativeFrameworkSource::Server => yichen_contracts::pdi_relay_canonical_sha256(&(
            "native-framework-media.v1", &scope.epoch, workspace, response,
        )),
        NativeFrameworkSource::PersonalAi { event_id } => yichen_contracts::pdi_relay_canonical_sha256(&(
            "native-framework-personal-ai-media.v1", &scope.epoch, workspace, response, event_id,
        )),
    }.map_err(error)?;
    let context = AuthenticatedTransferContext {
        source_id: workspace.into(),
        actor: TransferActor::LocalCaller {
            caller_id: scope.native.native_principal_id.clone(),
            device_id: scope.native.device_id.clone(),
        },
        session_binding: format!("native-framework-{}", &digest[..32]),
        connection_epoch: 1,
    };
    context.validate().map_err(error)?;
    Ok(context)
}

fn native_framework_service_for(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    workspace: &str,
    thread: &str,
    response: &str,
    source: NativeFrameworkSource,
) -> Result<(Arc<ConversationMediaTransferService>, AuthenticatedTransferContext), CoreError> {
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope).map_err(error)?;
    let key = match &source {
        NativeFrameworkSource::Server => {
            let owner = super::current_server_owner(app, scope, false)
                .map_err(error)?.ok_or(CoreError::SourceUnavailable)?;
            if !matches!(owner.binding.scope(),PdiRelayScopeV1::Server {workspace_id,..} if workspace_id==workspace) {
                return Err(CoreError::AuthorizationDenied);
            }
            format!("native-framework:{workspace}:{response}")
        }
        NativeFrameworkSource::PersonalAi { event_id } => {
            if workspace != scope.native.personal_workspace_id { return Err(CoreError::AuthorizationDenied); }
            format!("native-framework-personal-ai:{workspace}:{response}:{event_id}")
        }
    };
    let context = native_framework_context(scope, workspace, response, &source)?;
    let service = app
        .state::<DesktopTransferHostState>()
        .for_conversation_media(
            app,
            scope,
            &key,
            Arc::new(MediaHost::NativeFramework(
                app.clone(),
                scope.clone(),
                workspace.into(),
                thread.into(),
                response.into(),
                source,
            )),
        )?;
    Ok((service, context))
}
pub(crate) fn native_human_service(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    workspace: &str,
    _conversation: &str,
) -> Result<
    (
        Arc<ConversationMediaTransferService>,
        AuthenticatedTransferContext,
        PdiRelayScopeV1,
    ),
    CoreError,
> {
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope).map_err(error)?;
    let (host, context, media_scope, key) = if workspace == scope.native.personal_workspace_id {
        let digest = yichen_contracts::pdi_relay_canonical_sha256(&(
            "native-personal-media.v1",
            &scope.epoch,
            workspace,
        ))
        .map_err(error)?;
        (
            MediaHost::LocalPersonal(app.clone(), scope.clone()),
            AuthenticatedTransferContext {
                source_id: ConversationMediaTransferBindingV1::source_namespace(
                    &host_ref(scope),
                    &source(scope),
                )
                .map_err(error)?,
                actor: TransferActor::TrustedDevice {
                    owner_id: scope.native.owner_person_id.clone(),
                    device_id: scope.native.device_id.clone(),
                },
                session_binding: format!("native-personal-{}", &digest[..32]),
                connection_epoch: 1,
            },
            PdiRelayScopeV1::Personal {
                workspace_id: workspace.into(),
            },
            format!("native-personal:{workspace}"),
        )
    } else {
        let (session, store, sessions, server_id) =
            crate::local_server_capability::media_owner_session(app, scope, workspace)
                .map_err(error)?;
        let context = crate::server_pixel_room_appearance::original_server_transfer_context(
            &scope.epoch,
            &session,
        )?;
        (
            MediaHost::LocalServer(app.clone(), scope.clone(), session, store, sessions),
            context,
            PdiRelayScopeV1::Server {
                server_id,
                workspace_id: workspace.into(),
            },
            format!("native-server:{workspace}"),
        )
    };
    context.validate().map_err(error)?;
    let service = app
        .state::<DesktopTransferHostState>()
        .for_conversation_media(app, scope, &key, Arc::new(host))?;
    Ok((service, context, media_scope))
}

pub(crate) fn native_framework_media_attachment(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    workspace: &str,
    conversation: &str,
    message: &str,
    media: &yichen_contracts::ConversationMediaRefV1,
) -> Result<String, CoreError> {
    let identity = app.state::<DesktopIdentityState>();
    let _native = identity.enter_interconnect_commit(scope).map_err(error)?;
    let account = &scope.native.native_principal_id;
    if workspace != scope.native.personal_workspace_id
        || (conversation != account.as_str() && !crate::framework_connector::valid_framework_session_id(conversation))
        || !crate::interconnect_preferences::PersonalBeichenPreferenceStore::load(&scope.profile)
            .map_err(error)?
    {
        return Err(CoreError::AuthorizationDenied);
    }
    media.validate().map_err(error)?;
    let result = app
        .state::<DesktopBeichenState>()
        .framework_operation(
            &scope.native.owner_person_id,
            "framework.content_media_snapshot",
            json!({"workspace_id":workspace,"account_id":account,
            "conversation_id":conversation,"message_id":message,"media_id":media.media_id}),
            &ipc::fresh_trace().map_err(error)?,
        )
        .map_err(error)?;
    let returned: yichen_contracts::ConversationMediaRefV1 = serde_json::from_value(
        result
            .get("media_ref")
            .cloned()
            .ok_or(CoreError::Conflict)?,
    )
    .map_err(error)?;
    if returned != *media {
        return Err(CoreError::Conflict);
    }
    result
        .get("attachment_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or(CoreError::Conflict)
}

impl ConversationMediaNativeHost for MediaHost {
    fn capture_for_task(
        &self,
        context: &AuthenticatedTransferContext,
        binding: &ConversationMediaTransferBindingV1,
    ) -> Result<Arc<dyn ConversationMediaNativeAuthority>, CoreError> {
        binding.validate().map_err(error)?;
        context.validate().map_err(error)?;
        let (expires, peer) = match self {
            Self::Personal(weak) => {
                let host = weak.upgrade().ok_or(CoreError::Revoked)?;
                original_peer(&host)?;
                let snapshot = host
                    .sessions
                    .lock()
                    .map_err(|_| CoreError::StorageUnavailable)?
                    .get(&context.session_binding)
                    .cloned()
                    .ok_or(CoreError::Revoked)?;
                if peer_transfer(
                    &host.host_scope,
                    &context.session_binding,
                    &snapshot,
                    binding,
                )? != *context
                {
                    return Err(CoreError::Revoked);
                }
                (
                    snapshot
                        .expires_at_unix_ms
                        .min(snapshot.idle_expires_at_unix_ms),
                    Some(snapshot),
                )
            }
            Self::Server(weak, app, scope) => {
                let host = weak.upgrade().ok_or(CoreError::Revoked)?;
                super::super::check_host_authorization_source(&host, app, scope).map_err(error)?;
                let (session, _) = host
                    .session_store
                    .qualify_current_session_context_readonly(&context.session_binding)
                    .map_err(error)?;
                host.session_store
                    .assert_shared_session(&session.workspace_id, &session.session_id)
                    .map_err(error)?;
                if crate::server_pixel_room_appearance::original_server_transfer_context(
                    &scope.epoch,
                    &session,
                )? != *context
                {
                    return Err(CoreError::Revoked);
                }
                (
                    session
                        .expires_at_unix_ms
                        .min(session.idle_expires_at_unix_ms),
                    None,
                )
            }
            Self::LocalPersonal(_, scope) => {
                if context.source_id
                    != ConversationMediaTransferBindingV1::source_namespace(
                        &host_ref(scope),
                        &source(scope),
                    )
                    .map_err(error)?
                    || context.actor
                        != (TransferActor::TrustedDevice {
                            owner_id: scope.native.owner_person_id.clone(),
                            device_id: scope.native.device_id.clone(),
                        })
                {
                    return Err(CoreError::Revoked);
                }
                (now()?.saturating_add(24 * 60 * 60 * 1000), None)
            }
            Self::LocalServer(_, scope, session, _, _) => {
                if crate::server_pixel_room_appearance::original_server_transfer_context(
                    &scope.epoch,
                    session,
                )? != *context
                {
                    return Err(CoreError::Revoked);
                }
                (
                    session
                        .expires_at_unix_ms
                        .min(session.idle_expires_at_unix_ms),
                    None,
                )
            }
            Self::NativeFramework(_, scope, workspace, _, response, source) => {
                if *context != native_framework_context(scope, workspace, response, source)? {
                    return Err(CoreError::Revoked);
                }
                (now()?.saturating_add(24 * 60 * 60 * 1000), None)
            }
        };
        let authority = Arc::new(MediaAuthority {
            host: self.clone(),
            context: context.clone(),
            expires,
            peer,
        });
        authority.with_current(
            context,
            binding,
            AuthorizationPoint::Enqueue,
            &mut |_, _| Ok(()),
        )?;
        Ok(authority)
    }
}

impl MediaAuthority {
    fn effect(
        &self,
        context: &AuthenticatedTransferContext,
        binding: &ConversationMediaTransferBindingV1,
        receipt: Option<&TransferCommitReceipt>,
        effect: &mut dyn FnMut(&str, &str) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        if *context != self.context || now()? >= self.expires {
            return Err(CoreError::Revoked);
        }
        match &self.host {
            MediaHost::Personal(weak) => self.peer_effect(weak, context, binding, receipt, effect),
            MediaHost::Server(weak, app, scope) => {
                let host = weak.upgrade().ok_or(CoreError::Revoked)?;
                super::super::check_host_authorization_source(&host, app, scope).map_err(error)?;
                if !matches!(binding.scope(),PdiRelayScopeV1::Server {server_id,workspace_id}
                    if server_id==&host.license.claims.server_id && workspace_id==&host.license.claims.workspace_id)
                {
                    return Err(CoreError::AuthorizationDenied);
                }
                let (session, qualified) = host
                    .session_store
                    .qualify_current_session_context_readonly(&context.session_binding)
                    .map_err(error)?;
                host.session_store
                    .assert_shared_session(&session.workspace_id, &session.session_id)
                    .map_err(error)?;
                if crate::server_pixel_room_appearance::original_server_transfer_context(
                    &scope.epoch,
                    &session,
                )? != *context
                {
                    return Err(CoreError::Revoked);
                }
                let capability =
                    if binding.is_upload() {
                        "conversation.write"
                    } else {
                        "conversation.read"
                    };
                if !host
                    .session_store
                    .session_has_capability(&session.session_id, capability, qualified)
                    .map_err(error)?
                {
                    return Err(CoreError::AuthorizationDenied);
                }
                let profile = super::super::ServerContentProfile::for_device(session.device_type);
                let page = super::super::file_projection::page_for_session(
                    &host,
                    &yichen_server::ServerWorkspacePageRequest {
                        workspace_id: session.workspace_id.clone(),
                        session_id: session.session_id.clone(),
                        member_id: session.member_id.clone(),
                        session_policy_generation: session.policy_generation,
                    },
                    !profile.is_mobile()
                        && super::super::file_projection::installed_metadata(
                            &host, &session, qualified,
                        )
                        .map_err(error)?,
                    profile,
                    "remote.capability_forbidden",
                )
                .map_err(error)?;
                let remote = RemoteCapabilitySession::from_established(
                    &session,
                    &session.workspace_id,
                    &session.session_id,
                )
                .map_err(error)?
                .with_content_profile(profile);
                let auth = host
                    .capability_adapters
                    .conversation_media_authorization(&remote, &page, binding, qualified)
                    .map_err(error)?;
                let (key, _) = host
                    .session_store
                    .shared_session_device_public_key_current(
                        &session.workspace_id,
                        &session.session_id,
                    )
                    .map_err(error)?;
                let store = crate::server_authorization_commands::store_for_app_scope(
                    app, scope, qualified,
                )
                .map_err(error)?;
                let shared = yichen_server::SharedMemberContext::from_authenticated_session(
                    session.workspace_id.clone(),
                    session.session_id.clone(),
                )
                .map_err(error)?;
                store
                    .with_shared_device_effect_if_active(
                        &shared,
                        None,
                        &session.member_id,
                        &session.device_id,
                        &key,
                        qualified,
                        || {
                            let identity = app.state::<DesktopIdentityState>();
                            let _native =
                                identity.enter_interconnect_commit(scope).map_err(error)?;
                            effect(auth.scope_id(), auth.actor_id())?;
                            if let Some(receipt) = receipt {
                                host.capability_adapters
                                    .register_conversation_media_snapshot(&auth, receipt, now()?)
                                    .map_err(error)?;
                            }
                            Ok(())
                        },
                    )
                    .map_err(|error| match error {
                        yichen_server::ServerAuthorizedEffectError::Effect(error) => error,
                        yichen_server::ServerAuthorizedEffectError::EffectUncertain => {
                            CoreError::EffectUncertain
                        }
                        _ => CoreError::Revoked,
                    })
            }
            MediaHost::LocalPersonal(app, scope) => {
                let mut failure = None;
                super::with_native_owner(app, scope, |store, principal, admission| {
                    let auth = store.authorize_personal_media(
                        principal,
                        admission,
                        binding,
                        now().map_err(|_| ServerConversationError::native_admission_rejected())?,
                    )?;
                    let _native = admission.enter(principal)?;
                    if let Err(error) = effect(auth.scope_id(), auth.actor_id()) {
                        failure = Some(error);
                        return Err(ServerConversationError::native_admission_rejected());
                    }
                    if let Some(receipt) = receipt {
                        store.register_media_snapshot(
                            &auth,
                            receipt,
                            ipc::unix_time_ms().map_err(|_| {
                                ServerConversationError::native_admission_rejected()
                            })?,
                        )?;
                    }
                    Ok(())
                })
                .map_err(|_| failure.unwrap_or(CoreError::Revoked))
            }
            MediaHost::LocalServer(app, scope, session, store, sessions) => {
                let identity = app.state::<DesktopIdentityState>();
                let (current, qualified) = sessions
                    .qualify_current_session_context_readonly(&session.session_id)
                    .map_err(error)?;
                if crate::server_pixel_room_appearance::original_server_transfer_context(
                    &scope.epoch,
                    &current,
                )? != *context
                {
                    return Err(CoreError::Revoked);
                }
                // LocalServer is admitted by NativeHost, not a remote bearer grant.
                // Keep current session, message ownership and native commit checks.
                let auth = store
                    .authorize_server_media(
                        &yichen_contracts::ServerConversationSessionRequest {
                            workspace_id: session.workspace_id.clone(),
                            session_id: session.session_id.clone(),
                            member_id: session.member_id.clone(),
                            session_policy_generation: session.policy_generation,
                        },
                        binding,
                        qualified,
                    )
                    .map_err(error)?;
                let _native = identity.enter_interconnect_commit(scope).map_err(error)?;
                effect(auth.scope_id(), auth.actor_id())?;
                if let Some(receipt) = receipt {
                    store
                        .register_media_snapshot(&auth, receipt, now()?)
                        .map_err(error)?;
                }
                Ok(())
            }
            MediaHost::NativeFramework(app, scope, workspace, thread, response, source) => {
                if binding.conversation_id() != thread
                    || !matches!(binding,ConversationMediaTransferBindingV1::Upload {binding} if matches!(&binding.publication,ConversationMediaPublicationV1::NativeReply {response_id} if response_id==response))
                {
                    return Err(CoreError::AuthorizationDenied);
                }
                if let NativeFrameworkSource::PersonalAi { event_id } = source {
                    if workspace != &scope.native.personal_workspace_id { return Err(CoreError::Revoked); }
                    let mut failure = None;
                    return super::with_native_owner(app, scope, |store, principal, admission| {
                        let auth = store.authorize_personal_native_ai_media(principal, admission, event_id, binding,
                            now().map_err(|_| ServerConversationError::native_admission_rejected())?)?;
                        let _native = admission.enter(principal)?;
                        if let Err(error) = effect(auth.scope_id(), auth.actor_id()) {
                            failure = Some(error);
                            return Err(ServerConversationError::native_admission_rejected());
                        }
                        if let Some(receipt) = receipt {
                            store.register_media_snapshot(&auth, receipt,
                                now().map_err(|_| ServerConversationError::native_admission_rejected())?)?;
                        }
                        Ok(())
                    }).map_err(|_| failure.unwrap_or(CoreError::Revoked));
                }
                let owner = super::current_server_owner(app, scope, false)
                    .map_err(error)?
                    .ok_or(CoreError::Revoked)?;
                if !matches!(owner.binding.scope(),PdiRelayScopeV1::Server {workspace_id,..} if workspace_id==*workspace)
                {
                    return Err(CoreError::Revoked);
                }
                let auth = owner
                    .store
                    .authorize_framework_media(workspace, thread, binding, now()?)
                    .map_err(error)?;
                let identity = app.state::<DesktopIdentityState>();
                let _native = identity.enter_interconnect_commit(scope).map_err(error)?;
                effect(auth.scope_id(), auth.actor_id())?;
                if let Some(receipt) = receipt {
                    owner
                        .store
                        .register_media_snapshot(&auth, receipt, now()?)
                        .map_err(error)?;
                }
                Ok(())
            }
        }
    }

    fn peer_effect(
        &self,
        weak: &Weak<PeerHostContext>,
        context: &AuthenticatedTransferContext,
        binding: &ConversationMediaTransferBindingV1,
        receipt: Option<&TransferCommitReceipt>,
        effect: &mut dyn FnMut(&str, &str) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        let host = weak.upgrade().ok_or(CoreError::Revoked)?;
        original_peer(&host)?;
        let app = host.app_handle.as_ref().ok_or(CoreError::Revoked)?;
        let runtime = app.state::<DesktopInterconnectState>();
        let identity = app.state::<DesktopIdentityState>();
        let snapshot = self.peer.as_ref().ok_or(CoreError::Revoked)?;
        super::check_host_scope(&host, &runtime.keepalive_stopped).map_err(error)?;
        if peer_transfer(
            &host.host_scope,
            &context.session_binding,
            snapshot,
            binding,
        )? != *context
        {
            return Err(CoreError::Revoked);
        }
        if matches!(
            binding,
            ConversationMediaTransferBindingV1::FrameworkDownload { .. }
        ) {
            self.framework_lookup(&host, context, binding)?;
            let _native = identity
                .enter_interconnect_commit(&host.host_scope)
                .map_err(error)?;
            super::super::verify_personal_link_session_fence(
                snapshot,
                &host,
                &runtime.keepalive_stopped,
                now()?,
            )
            .map_err(error)?;
            if matches!(snapshot.binding, PeerSessionBinding::LegacySameRoot) {
                host.trust
                    .revalidate_same_root_session(
                        host.host_identity.identity_public_key(),
                        &host.host_device_id,
                        &host.workspace_id,
                        &snapshot.person_id,
                        &snapshot.device_id,
                        &snapshot.device_public_key,
                    )
                    .map_err(error)?;
            }
            let sessions = host
                .sessions
                .lock()
                .map_err(|_| CoreError::StorageUnavailable)?;
            if !super::session_matches_prepared_snapshot(
                sessions.get(&context.session_binding),
                snapshot,
                now()?,
            ) {
                return Err(CoreError::Revoked);
            }
            return effect(
                &host.workspace_id,
                &crate::auth::native_device_principal_id(&snapshot.person_id, &snapshot.device_id)
                    .map_err(error)?,
            );
        }
        let PeerSessionBinding::PdiClient {
            authority,
            client_version,
            capabilities,
        } = &snapshot.binding
        else {
            return Err(CoreError::AuthorizationDenied);
        };
        if client_version != yichen_contracts::PDI_CLIENT_V3_VERSION
            || yichen_contracts::validate_pdi_client_capabilities_for_version(
                client_version,
                capabilities,
            )
            .is_err()
        {
            return Err(CoreError::AuthorizationDenied);
        }
        let prepared = host
            .trust
            .prepare_personal_session_authorization(authority)
            .map_err(error)?;
        let principal =
            super::conversation_principal(&host, prepared.current_authority()).map_err(error)?;
        let admission = NativeConversationAdmission {
            identity: &identity,
            scope: &host.host_scope,
            trust: &host.trust,
            prepared,
            idle_expires_at_unix_ms: snapshot.idle_expires_at_unix_ms,
            expires_at_unix_ms: snapshot.expires_at_unix_ms,
            principal: &principal,
            stop: &runtime.keepalive_stopped,
            session_fence: Some(NativePdiSessionFence {
                sessions: &host.sessions,
                session_id: &context.session_binding,
                snapshot,
            }),
        };
        let personal =
            super::conversation_store(&host, &runtime.keepalive_stopped).map_err(error)?;
        let server = if matches!(binding.scope(), PdiRelayScopeV1::Server { .. }) {
            super::current_server_owner(app, &host.host_scope, false).map_err(error)?
        } else {
            None
        };
        let (store, server_binding) =
            super::relay_store(binding.scope(), &host, &personal, server.as_ref())
                .map_err(error)?;
        let auth = if matches!(binding,ConversationMediaTransferBindingV1::Upload {binding} if matches!(binding.publication,ConversationMediaPublicationV1::AiReply {..}))
            || matches!(binding.scope(), PdiRelayScopeV1::Server { .. })
        {
            store
                .authorize_pdi_media(&principal, &admission, binding, server_binding, now()?)
                .map_err(error)?
        } else {
            store
                .authorize_personal_media(&principal, &admission, binding, now()?)
                .map_err(error)?
        };
        let _native = admission.enter(&principal).map_err(error)?;
        effect(auth.scope_id(), auth.actor_id())?;
        if let Some(receipt) = receipt {
            store
                .register_media_snapshot(&auth, receipt, now()?)
                .map_err(error)?;
        }
        Ok(())
    }

    fn framework_lookup(
        &self,
        host: &PeerHostContext,
        context: &AuthenticatedTransferContext,
        binding: &ConversationMediaTransferBindingV1,
    ) -> Result<String, CoreError> {
        let ConversationMediaTransferBindingV1::FrameworkDownload { binding } = binding else {
            return Err(CoreError::AuthorizationDenied);
        };
        let peer = self.peer.as_ref().ok_or(CoreError::Revoked)?;
        if matches!(peer.binding, PeerSessionBinding::PdiClient { .. }) {
            return Err(CoreError::AuthorizationDenied);
        }
        let account = crate::auth::native_device_principal_id(&peer.person_id, &peer.device_id)
            .map_err(error)?;
        if binding.scope
            != (PdiRelayScopeV1::Personal {
                workspace_id: host.workspace_id.clone(),
            })
            || (binding.conversation_id != account
                && !crate::framework_connector::valid_framework_session_id(&binding.conversation_id))
        {
            return Err(CoreError::AuthorizationDenied);
        }
        if !crate::interconnect_preferences::PersonalBeichenPreferenceStore::load(
            &host.host_scope.profile,
        )
        .map_err(error)?
        {
            return Err(CoreError::Revoked);
        }
        let app = host.app_handle.as_ref().ok_or(CoreError::Revoked)?;
        let result=app.state::<DesktopBeichenState>().framework_operation(&host.host_scope.native.owner_person_id,"framework.content_media_snapshot",
            json!({"workspace_id":host.workspace_id,"account_id":account,"conversation_id":binding.conversation_id,"message_id":binding.message_id,"media_id":binding.media_ref.media_id}),&ipc::fresh_trace().map_err(error)?).map_err(error)?;
        let media: yichen_contracts::ConversationMediaRefV1 = serde_json::from_value(
            result
                .get("media_ref")
                .cloned()
                .ok_or(CoreError::Conflict)?,
        )
        .map_err(error)?;
        let attachment = result
            .get("attachment_id")
            .and_then(Value::as_str)
            .ok_or(CoreError::Conflict)?;
        if media != binding.media_ref || context != &self.context {
            return Err(CoreError::Conflict);
        }
        Ok(attachment.into())
    }
}

impl ConversationMediaNativeAuthority for MediaAuthority {
    fn expires_at_unix_ms(&self) -> u64 {
        self.expires
    }
    fn with_current(
        &self,
        context: &AuthenticatedTransferContext,
        binding: &ConversationMediaTransferBindingV1,
        _point: AuthorizationPoint,
        effect: &mut dyn FnMut(&str, &str) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        self.effect(context, binding, None, effect)
    }
    fn with_commit(
        &self,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        binding: &ConversationMediaTransferBindingV1,
        receipt: &TransferCommitReceipt,
        effect: &mut dyn FnMut(&str, &str) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        binding
            .validate_task(descriptor, &context.actor)
            .map_err(error)?;
        if receipt.identity != descriptor.identity || receipt.actor != context.actor {
            return Err(CoreError::Conflict);
        }
        self.effect(context, binding, Some(receipt), effect)
    }
    fn current_device_key(
        &self,
        context: &AuthenticatedTransferContext,
    ) -> Result<PublicSigningKey, CoreError> {
        if context != &self.context {
            return Err(CoreError::Revoked);
        }
        match &self.host {
            MediaHost::Personal(_) => decode_identity_public_key(
                &self
                    .peer
                    .as_ref()
                    .ok_or(CoreError::Revoked)?
                    .device_public_key,
            )
            .map_err(error),
            MediaHost::Server(weak, _, _) => {
                let host = weak.upgrade().ok_or(CoreError::Revoked)?;
                let (key, _) = host
                    .session_store
                    .shared_session_device_public_key_current(
                        &context.source_id,
                        &context.session_binding,
                    )
                    .map_err(error)?;
                decode_identity_public_key(&key).map_err(error)
            }
            MediaHost::LocalPersonal(_, scope)
            | MediaHost::LocalServer(_, scope, _, _, _)
            | MediaHost::NativeFramework(_, scope, _, _, _, _) => {
                decode_identity_public_key(&scope.device_public_key).map_err(error)
            }
        }
    }
    fn personal_source(&self) -> Option<(PdiHostSourceRefV1, PdiSoftwareSourceRefV1)> {
        match &self.host {
            MediaHost::Personal(weak) => {
                let host = weak.upgrade()?;
                let peer = self.peer.as_ref()?;
                let source = match &peer.binding {
                    PeerSessionBinding::PdiClient { authority, .. } => {
                        super::sending_source_ref(authority)
                    }
                    _ => legacy_source(peer),
                };
                Some((host_ref(&host.host_scope), source))
            }
            MediaHost::LocalPersonal(_, scope) => Some((host_ref(scope), source(scope))),
            _ => None,
        }
    }
    fn read_framework_source(
        &self,
        context: &AuthenticatedTransferContext,
        binding: &ConversationMediaTransferBindingV1,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        let MediaHost::Personal(weak) = &self.host else {
            return Err(CoreError::AuthorizationDenied);
        };
        let host = weak.upgrade().ok_or(CoreError::Revoked)?;
        let app = host.app_handle.as_ref().ok_or(CoreError::Revoked)?;
        let mut bytes = None;
        self.effect(context, binding, None, &mut |_, _| {
            let ConversationMediaTransferBindingV1::FrameworkDownload { binding } = binding else {
                return Err(CoreError::Conflict);
            };
            let attachment_id = self.framework_lookup(
                &host,
                context,
                &ConversationMediaTransferBindingV1::FrameworkDownload {
                    binding: binding.clone(),
                },
            )?;
            bytes = Some(
                app.state::<yichen_transfer::ConversationAttachmentStore>()
                    .read_archived_media(
                        &host.host_scope.native.owner_person_id,
                        &attachment_id,
                        &binding.media_ref,
                        offset,
                        length,
                        now()?,
                    )
                    .map_err(error)?,
            );
            Ok(())
        })?;
        bytes.ok_or(CoreError::SourceUnavailable)
    }
}

pub(super) fn handles(operation: &str) -> bool {
    matches!(operation, PDI_OPERATION | FRAMEWORK_OPERATION)
}
pub(in crate::interconnect_runtime) fn server_route(
    action: &TransferManagementRequest,
    selection: Result<Option<bool>, CoreError>,
) -> Result<bool, &'static str> {
    match selection.map_err(super::super::transfer_host_runtime::control_error)? {
        Some(media) => Ok(media),
        None if matches!(action, TransferManagementRequest::Query { .. }) => {
            Err("transfer.request_not_found")
        }
        None => Err("transfer.conflict"),
    }
}
pub(super) fn validate(request: &RemoteRequestEnvelope<Value>) -> Result<(), &'static str> {
    if !handles(&request.operation) {
        return Err("remote.unsupported_operation");
    }
    request
        .validate()
        .map_err(|_| "workspace.invalid_request")?;
    let action: TransferManagementRequest =
        serde_json::from_value(request.payload.clone()).map_err(|_| "transfer.invalid_request")?;
    action.validate().map_err(|_| "transfer.invalid_request")?;
    let (effect, key) = yichen_interconnect::client::transfer_effect_and_key(&action);
    if effect != request.effect {
        return Err("remote.capability_effect_mismatch");
    }
    match key {
        Some(key) => {
            let id = request
                .idempotency
                .as_ref()
                .ok_or("remote.idempotency_required")?;
            if id.scope != request.operation
                || id.key
                    != yichen_contracts::transfer_operation_wire_key(key)
                        .map_err(|_| "transfer.invalid_request")?
                || id.request_fingerprint != super::canonical_digest(&request.payload)?
            {
                return Err("remote.idempotency_binding_invalid");
            }
        }
        None if request.idempotency.is_some() => return Err("remote.idempotency_unexpected"),
        _ => {}
    }
    Ok(())
}
pub(super) fn dispatch(
    request: &RemoteRequestEnvelope<Value>,
    context: &PeerHostContext,
    _stop: &AtomicBool,
    time: u64,
) -> Result<Value, (&'static str, bool)> {
    let known = |code| (code, false);
    validate(request).map_err(known)?;
    if request.workspace_id != context.workspace_id {
        return Err(known("workspace.source_mismatch"));
    }
    let RemoteRequestScope::Session { session_id } = &request.scope else {
        return Err(known("remote.session_required"));
    };
    let peer = context
        .sessions
        .lock()
        .map_err(|_| known("remote.session_unavailable"))?
        .get(session_id)
        .cloned()
        .ok_or(known("remote.session_expired"))?;
    let action: TransferManagementRequest = serde_json::from_value(request.payload.clone())
        .map_err(|_| known("transfer.invalid_request"))?;
    let host = original_peer(context).map_err(|_| known("remote.session_expired"))?;
    let service = service_for_personal(&host).map_err(|_| known("transfer.runtime_unavailable"))?;
    let binding = match &action {
        TransferManagementRequest::Enqueue { request } => match &request.resource {
            yichen_contracts::TransferResourceRequest::ConversationMediaUpload {
                binding, ..
            } => Some(ConversationMediaTransferBindingV1::Upload {
                binding: binding.clone(),
            }),
            yichen_contracts::TransferResourceRequest::ConversationMediaDownload {
                binding,
                ..
            } => Some(ConversationMediaTransferBindingV1::Download {
                binding: binding.clone(),
            }),
            yichen_contracts::TransferResourceRequest::FrameworkConversationMediaDownload {
                binding,
                ..
            } => Some(ConversationMediaTransferBindingV1::FrameworkDownload {
                binding: binding.clone(),
            }),
            yichen_contracts::TransferResourceRequest::ConversationFileUpload {binding,..}=>Some(ConversationMediaTransferBindingV1::FileUpload {binding:binding.clone()}),
            yichen_contracts::TransferResourceRequest::ConversationFileDownload {binding,..}=>Some(ConversationMediaTransferBindingV1::FileDownload {binding:binding.clone()}),
            _ => return Err(known("transfer.invalid_request")),
        },
        _ => None,
    };
    if request.operation == PDI_OPERATION
        && !matches!(peer.binding,PeerSessionBinding::PdiClient {ref client_version,..} if client_version==yichen_contracts::PDI_CLIENT_V3_VERSION)
        || request.operation == FRAMEWORK_OPERATION
            && matches!(peer.binding, PeerSessionBinding::PdiClient { .. })
    {
        return Err(known("remote.unsupported_operation"));
    }
    let transfer = if let Some(binding) = binding.as_ref() {
        peer_transfer(&context.host_scope, session_id, &peer, binding)
    } else {
        let is_framework = request.operation == FRAMEWORK_OPERATION;
        let source = match &peer.binding {
            PeerSessionBinding::PdiClient { authority, .. } => super::sending_source_ref(authority),
            _ => legacy_source(&peer),
        };
        let source_id = if is_framework {
            let digest = yichen_contracts::pdi_relay_canonical_sha256(&(
                "yichen.transfer.framework.conversation.media.source.v1",
                host_ref(&context.host_scope),
                &source.person_id,
                &source.device_id,
            ))
            .map_err(|_| known("transfer.invalid_request"))?;
            format!("framework-conversation-media-{digest}")
        } else {
            ConversationMediaTransferBindingV1::source_namespace(
                &host_ref(&context.host_scope),
                &source,
            )
            .map_err(|_| known("transfer.invalid_request"))?
        };
        Ok(AuthenticatedTransferContext {
            source_id,
            actor: TransferActor::TrustedDevice {
                owner_id: peer.person_id.clone(),
                device_id: peer.device_id.clone(),
            },
            session_binding: session_id.clone(),
            connection_epoch: match &peer.binding {
                PeerSessionBinding::PdiClient { authority, .. } => authority.trust_generation(),
                _ => 1,
            },
        })
    }
    .map_err(|_| known("transfer.invalid_request"))?;
    if let TransferManagementRequest::Query { identity } = &action
        && !service.has_task(&transfer, identity).map_err(|error| {
            (
                super::super::transfer_host_runtime::control_error(error),
                error == CoreError::EffectUncertain,
            )
        })?
    {
        return Err(known("transfer.request_not_found"));
    }
    serde_json::to_value(
        service
            .manage(transfer, action, time)
            .map_err(|error| {
                (
                    super::super::transfer_host_runtime::control_error(error),
                    error == CoreError::EffectUncertain,
                )
            })?
            .ok_or(known("conversation.file_not_found"))?,
    )
    .map_err(|_| known("transfer.response_invalid"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordinary_file_missing_control_label_is_preserved() {
        assert_eq!(
            crate::interconnect_runtime::map_remote_failure("conversation.file_not_found"),
            "conversation.file_not_found"
        );
        assert_eq!(
            crate::interconnect_runtime::map_remote_failure("transfer.storage_unavailable"),
            "transfer.storage_unavailable"
        );
    }
    fn identity() -> yichen_contracts::UnifiedTransferIdentity {
        yichen_contracts::canonical_transfer_identity(
            "workspace",
            &TransferActor::TrustedDevice {
                owner_id: "a".repeat(64),
                device_id: "b".repeat(32),
            },
            "media-operation",
        )
        .unwrap()
    }
    #[test]
    fn conversation_media_control_preserves_original_effect_key_and_fingerprint() {
        let action = TransferManagementRequest::RenewTicket {
            identity: identity(),
        };
        let request = yichen_interconnect::client::personal_conversation_media_transfer_request(
            "workspace",
            &"c".repeat(32),
            &action,
            1,
        )
        .unwrap();
        validate(&request).unwrap();
        let mut changed = request.clone();
        changed.effect = RemoteRequestEffect::ReadOnly;
        assert_eq!(validate(&changed), Err("remote.capability_effect_mismatch"));
        let mut changed = request.clone();
        changed.idempotency.as_mut().unwrap().key = "d".repeat(32);
        assert_eq!(
            validate(&changed),
            Err("remote.idempotency_binding_invalid")
        );
        let mut changed = request;
        changed.payload["identity"]["transfer_id"] = json!("e".repeat(32));
        assert_eq!(
            validate(&changed),
            Err("remote.idempotency_binding_invalid")
        );
    }
    #[test]
    fn server_query_only_reports_not_found_for_the_explicit_canonical_miss() {
        let query = TransferManagementRequest::Query {
            identity: identity(),
        };
        assert_eq!(
            server_route(&query, Ok(None)),
            Err("transfer.request_not_found")
        );
        assert_eq!(
            server_route(&query, Err(CoreError::Conflict)),
            Err("transfer.conflict")
        );
        assert_eq!(
            server_route(&query, Err(CoreError::StorageUnavailable)),
            Err("transfer.storage_unavailable")
        );
        assert_eq!(
            server_route(&query, Err(CoreError::AuthorizationDenied)),
            Err("transfer.denied")
        );
        assert_eq!(server_route(&query, Ok(Some(true))), Ok(true));
        assert_eq!(server_route(&query, Ok(Some(false))), Ok(false));
        assert_eq!(
            server_route(
                &TransferManagementRequest::RenewTicket {
                    identity: identity()
                },
                Ok(None)
            ),
            Err("transfer.conflict")
        );
    }
}
