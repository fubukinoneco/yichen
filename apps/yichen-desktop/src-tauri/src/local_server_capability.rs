use sha2::{Digest, Sha256};
use tauri::Manager;
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, IdempotencyContext, LocalServerWorkspacePageRequest,
    RemoteRequestEffect, ServerSessionEstablished, WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION, WorkspacePageDeclaration,
    WorkspaceRemoteCapabilityInvokeRequest, WorkspaceRemoteCapabilityInvokeResult,
    WorkspaceRemoteResourceRequest, WorkspaceRemoteResourceResult,
};
use yichen_server::{
    PostgresConversationStore, PostgresForumStore, PostgresPixelRoomStore,
    PostgresServerWorkspacePageStore, PostgresSessionStore, ServerWorkspaceContentCatalog,
    ServerWorkspacePageErrorKind, ServerWorkspacePageRequest,
};

use crate::auth::DesktopIdentityState;
use crate::component_host::DesktopComponentState;
use crate::ipc;
use crate::postgres::DesktopPostgresState;
use crate::remote_capability_adapter::{
    RemoteCapabilityAdapterRegistry, RemoteCapabilitySession,
    remote_pixel_room_resource_required_capability,
};
use crate::server_runtime_material::{DesktopServerRootCondition, DesktopServerRuntimeMaterial};

pub const LOCAL_SERVER_WORKSPACE_PAGE_COMMAND: &str = "server.local_workspace_page";
pub const LOCAL_SERVER_CAPABILITY_INVOKE_COMMAND: &str = "server.local_capability.invoke";
pub const LOCAL_SERVER_RESOURCE_INVOKE_COMMAND: &str = "server.local_resource.invoke";
const LOCAL_STORED_BEICHEN_POSITION_ACTION: &str = "pixel_room.local_stored_beichen_position";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredBeichenPositionArguments {
    server_id: String,
    member_id: String,
}

fn stored_position_arguments(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    access: LocalOwnerAccess,
) -> Result<StoredBeichenPositionArguments, &'static str> {
    if !matches!(access, LocalOwnerAccess::NativeHost)
        || request.content_id != "server.pixel_room" || request.effect != RemoteRequestEffect::ReadOnly
        || request.idempotency_key.is_some() {
        return Err("remote.capability_forbidden");
    }
    let args: StoredBeichenPositionArguments = serde_json::from_value(request.arguments.clone())
        .map_err(|_| "remote.capability_request_invalid")?;
    let id = |value: &str| value.len() == 32
        && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if !id(&args.server_id) || !id(&args.member_id) {
        return Err("remote.capability_request_invalid");
    }
    Ok(args)
}

#[derive(Clone, Copy)]
pub(crate) enum LocalOwnerAccess {
    NativeHost,
    ExistingProjection,
}

/// Reuses the existing native-owner page/session admission for local media.
/// This is not a shared-session or remote administrator shortcut.
pub(crate) fn media_owner_session(app:&tauri::AppHandle,scope:&crate::auth::AuthenticatedInterconnectScope,workspace:&str)
    ->Result<(ServerSessionEstablished,std::sync::Arc<PostgresConversationStore>,std::sync::Arc<PostgresSessionStore>,String),&'static str> {
    let identity=app.state::<DesktopIdentityState>();identity.check_interconnect_scope(scope)?;
    let postgres=app.state::<DesktopPostgresState>();let license=postgres.primary_server_public_license()?;
    if license.claims.workspace_id!=workspace{return Err("remote.capability_workspace_mismatch");}
    let clients=postgres.prepare_primary_server_operation_clients(&identity,&license,3)?;
    let [page_client,conversation_client,session_client]=clients.try_into().map_err(|_|"server.database_connection_failed")?;
    let components=app.state::<DesktopComponentState>();
    let catalog=crate::workspace_page::server_content_catalog(components.catalog_snapshot()?.components);
    let (session,_,_)=read_local_owner_page(&identity,&postgres,&license,&catalog,page_client,ipc::unix_time_ms()?.max(1),LocalOwnerAccess::NativeHost)?;
    identity.check_interconnect_scope(scope)?;
    Ok((session,std::sync::Arc::new(PostgresConversationStore::new(conversation_client)
        .with_direct_ai_availability(crate::interconnect_runtime::pdi::direct_ai_availability(app.clone(),scope.clone()))),std::sync::Arc::new(PostgresSessionStore::new(session_client)),license.claims.server_id))
}

pub fn page(
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    postgres: &DesktopPostgresState,
    request: CommandEnvelope<LocalServerWorkspacePageRequest>,
) -> Result<CommandResponseEnvelope<Option<WorkspacePageDeclaration>>, &'static str> {
    let trace = validate_request(&request, LOCAL_SERVER_WORKSPACE_PAGE_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "server.local_workspace_page_request_invalid")?;
    let page =
        page_for_authenticated_owner(identity, components, postgres, LocalOwnerAccess::NativeHost)?;
    succeeded(trace, request.command_id, page)
}

pub(crate) fn page_for_authenticated_owner(
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    postgres: &DesktopPostgresState,
    access: LocalOwnerAccess,
) -> Result<Option<WorkspacePageDeclaration>, &'static str> {
    if !identity.is_authenticated()? {
        return Err("identity.authentication_required");
    }
    let now = ipc::unix_time_ms()?.max(1);
    let inspection =
        DesktopServerRuntimeMaterial::inspect_root_read_only(&postgres.primary_server_root(), now)?;
    match inspection.condition {
        DesktopServerRootCondition::Missing => {
            return Ok(None);
        }
        DesktopServerRootCondition::Incomplete => {
            return Err("server.runtime_material_incomplete");
        }
        DesktopServerRootCondition::Invalid => {
            return Err("server.runtime_material_invalid");
        }
        DesktopServerRootCondition::Ready => {}
    }
    let license = inspection
        .public_material
        .ok_or("server.runtime_material_invalid")?
        .license;
    let client = postgres.connect_primary_server_database_with_license(identity, &license)?;
    identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    let catalog =
        crate::workspace_page::server_content_catalog(components.catalog_snapshot()?.components);
    let (_, page, _) =
        read_local_owner_page(identity, postgres, &license, &catalog, client, now, access)?;
    Ok(Some(page))
}

pub fn invoke(
    app: tauri::AppHandle,
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    postgres: &DesktopPostgresState,
    request: CommandEnvelope<WorkspaceRemoteCapabilityInvokeRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceRemoteCapabilityInvokeResult>, &'static str> {
    let trace = validate_request(&request, LOCAL_SERVER_CAPABILITY_INVOKE_COMMAND)?;
    let attachment_send=request.payload.content_id=="server.conversation"
        &&matches!(request.payload.action.as_str(),yichen_contracts::CONVERSATION_CONTENT_SEND_ACTION|yichen_contracts::CONVERSATION_FILE_SEND_ACTION);
    if attachment_send {
        request.payload.validate().map_err(|_|"remote.capability_request_invalid")?;
        let scope=identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        let owner=crate::interconnect_runtime::pdi::current_server_owner(&app,&scope,false)?.ok_or("workspace.business_unavailable")?;
        let origin=owner.binding.native_origin();
        let yichen_contracts::PdiOriginV1::Server {workspace_id,actor_ref,verified_native_owner:Some(native),..}=origin
            else{return Err("server.owner_authentication_required");};
        if workspace_id!=request.payload.workspace_id||native.native_principal_id!=scope.native.native_principal_id {
            return Err("server.owner_authentication_required");
        }
        // The wire author is the Server member; the verified native account is
        // separate origin evidence and must never replace that member ID.
        let invocation=crate::remote_capability_commands::invoke_attachment_send(request.payload.clone(),&actor_ref,
            |raw|invoke_for_authenticated_owner(app.clone(),identity,components,postgres,&raw,LocalOwnerAccess::NativeHost).map(|(result,_)|result),
            |invocation,args,thread|match args {
                crate::remote_capability_commands::AttachmentSendArguments::Image(args)=>
                    crate::interconnect_runtime::conversation_media_native::prepare_human_content_media(&app,&scope,
                        &invocation.workspace_id,thread,&args.mutation_id,&args.content),
                crate::remote_capability_commands::AttachmentSendArguments::File(args)=>
                    crate::interconnect_runtime::conversation_files_native::prepare_human_files(&app,&scope,
                        &invocation.workspace_id,thread,&args.mutation_id,&args.files),
            }.map_err(|(code,_)|code),
            ||identity.check_interconnect_scope(&scope));
        return match invocation.result {
            Ok(result)=>{
                crate::remote_capability_commands::complete_attachment_send_retention(&app,&scope,&request.payload,&result);
                crate::interconnect_debug::record_server_conversation_result(
                    true, &request.payload, &result, invocation.confirmed_by_receipt, &trace.trace_id,
                );
                succeeded(trace,request.command_id,result)
            },
            Err(code)=>{
                let error=crate::remote_capability_commands::content_send_error(code,invocation.send_dispatched,&trace.trace_id)?;
                CommandResponseEnvelope::failed(trace,request.command_id,error).map_err(|_|"desktop.response_envelope_unavailable")
            }
        };
    }
    let (result, origin) = invoke_for_authenticated_owner(
        app.clone(),
        identity,
        components,
        postgres,
        &request.payload,
        LocalOwnerAccess::NativeHost,
    )?;
    if matches!(request.payload.action.as_str(),yichen_contracts::CONVERSATION_CONTENT_RECEIPT_ACTION|yichen_contracts::CONVERSATION_FILE_RECEIPT_ACTION)
        && let Ok(Some(scope))=identity.authenticated_interconnect_scope() {
        crate::remote_capability_commands::complete_attachment_receipt_retention(&app,&scope,&request.payload,&result);
    }
    crate::interconnect_debug::record_server_conversation_result(
        true, &request.payload, &result, false, &trace.trace_id,
    );
    let response = succeeded(trace, request.command_id, result)?;
    if crate::remote_capability_commands::is_managed_server_session(&request.payload)
        && let Some(origin) = origin {
        let key = request.payload.idempotency_key.ok_or("remote.mutation_outcome_unknown")?;
        let idempotency = yichen_contracts::IdempotencyResult::new(key, origin)
            .map_err(|_| "remote.mutation_outcome_unknown")?;
        return response.with_idempotency(idempotency).map_err(|_| "remote.mutation_outcome_unknown");
    }
    Ok(response)
}

pub(crate) fn invoke_for_authenticated_owner(
    app: tauri::AppHandle,
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    postgres: &DesktopPostgresState,
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    access: LocalOwnerAccess,
) -> Result<
    (
        WorkspaceRemoteCapabilityInvokeResult,
        Option<yichen_contracts::IdempotencyResultOrigin>,
    ),
    &'static str,
> {
    request
        .validate()
        .map_err(|_| "remote.capability_request_invalid")?;
    if request.action == LOCAL_STORED_BEICHEN_POSITION_ACTION {
        let args = stored_position_arguments(request, access)?;
        let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        let license = postgres.primary_server_public_license()?;
        if license.claims.workspace_id != request.workspace_id || license.claims.server_id != args.server_id {
            return Err("remote.capability_workspace_mismatch");
        }
        let client = postgres.try_connect_primary_server_database_if_running_with_license(identity, &license)?
            .ok_or("postgres.runtime_unavailable")?;
        let stored = PostgresPixelRoomStore::new(client)
            .stored_beichen_position_for_local_host(&request.workspace_id, &args.member_id)
            .map_err(crate::remote_capability_adapter::map_pixel_room_error)?;
        identity.check_interconnect_scope(&scope)?;
        let result = WorkspaceRemoteCapabilityInvokeResult {
            content_id: request.content_id.clone(), action: request.action.clone(),
            data: serde_json::json!({"server_id":license.claims.server_id,"workspace_id":request.workspace_id,
                "member_id":args.member_id,"actor_kind":"beichen","stored_position":stored}),
        };
        result.validate().map_err(|_| "desktop.response_envelope_unavailable")?;
        return Ok((result, None));
    }
    let now = ipc::unix_time_ms()?.max(1);
    let license = postgres.primary_server_public_license()?;
    if license.claims.workspace_id != request.workspace_id {
        return Err("remote.capability_workspace_mismatch");
    }
    let [page_client, conversation_client, pixel_room_client] = postgres
        .prepare_primary_server_operation_clients(identity, &license, 3)?
        .try_into()
        .map_err(|_| "server.database_connection_failed")?;
    identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    let catalog =
        crate::workspace_page::server_content_catalog(components.catalog_snapshot()?.components);
    let (session, page, mut client) = read_local_owner_page(
        identity,
        postgres,
        &license,
        &catalog,
        page_client,
        now,
        access,
    )?;
    let idempotency = local_idempotency(request)?;
    let current_business_account = if request.content_id == crate::remote_capability_adapter::SERVER_CONVERSATION_CONTENT_ID
        && request.action == crate::remote_capability_adapter::CONVERSATION_DIRECTORY_ACTION {
        let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        let membership = yichen_server::PostgresMembershipStore::new(client);
        let creator = crate::server_runtime_binding::capture_local_server_creator(
            identity, &scope, &membership, &session.workspace_id)?;
        client = membership.into_client().map_err(|_| "server.owner_unavailable")?;
        let directory_app = app.clone();
        let workspace = session.workspace_id.clone();
        Some(std::sync::Arc::new(move |requested_workspace: &str, member: &str| {
            directory_app.state::<DesktopIdentityState>().check_interconnect_scope(&scope)?;
            if requested_workspace != workspace { return Err("remote.request_context_changed"); }
            Ok(creator.as_ref().map(|creator| creator.project_member(member)))
        }) as crate::remote_capability_adapter::CurrentBusinessAccountProjection)
    } else { None };
    let mut adapters = RemoteCapabilityAdapterRegistry::new(
        PostgresForumStore::new(client),
        PostgresConversationStore::new(conversation_client),
        PostgresPixelRoomStore::new(pixel_room_client),
    )
    .with_pixel_room_publication(crate::personal_pixel_room::publication_provider(
        app.clone(),
    ))
    .with_pixel_room_appearance(crate::server_pixel_room_appearance::appearance_provider(
        app.clone(),
    ))
    .with_framework(crate::framework_connector::server_operation(app.clone()));
    if let Some(scope)=identity.authenticated_interconnect_scope()? {
        adapters=adapters.with_direct_ai_availability(crate::interconnect_runtime::pdi::direct_ai_availability(app.clone(),scope));
    }
    if let Some(projection) = current_business_account {
        adapters = adapters.with_current_business_account(projection);
    }
    adapters=adapters.with_roster_projection(crate::interconnect_runtime::pdi::server_roster_projection_provider(app.clone()));
    if matches!(access,LocalOwnerAccess::NativeHost) {
        adapters=adapters.with_native_server_send(crate::interconnect_runtime::pdi::native_server_send_provider(app.clone()))
            .with_native_server_content_send(crate::interconnect_runtime::pdi::native_server_content_send_provider(app.clone()))
            .with_native_server_file_send(crate::interconnect_runtime::pdi::native_server_file_send_provider(app));
    }
    let (result, origin) = adapters.invoke_local_host(
        request,
        idempotency.as_ref(),
        RemoteCapabilitySession::from_established(
            &session,
            &request.workspace_id,
            &session.session_id,
        )?,
        &page,
        now,
    )?;
    record_successful_interaction_best_effort(
        postgres,
        adapters,
        &session.session_id,
        now,
        request.effect == RemoteRequestEffect::Mutation,
    );
    Ok((result, origin))
}

pub fn invoke_resource(
    app: tauri::AppHandle,
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    postgres: &DesktopPostgresState,
    request: CommandEnvelope<WorkspaceRemoteResourceRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceRemoteResourceResult>, &'static str> {
    let trace = validate_request(&request, LOCAL_SERVER_RESOURCE_INVOKE_COMMAND)?;
    let result = invoke_resource_for_authenticated_owner(
        app,
        identity,
        components,
        postgres,
        &request.payload,
        LocalOwnerAccess::NativeHost,
    )?;
    succeeded(trace, request.command_id, result)
}

pub(crate) fn invoke_resource_for_authenticated_owner(
    app: tauri::AppHandle,
    identity: &DesktopIdentityState,
    components: &DesktopComponentState,
    postgres: &DesktopPostgresState,
    request: &WorkspaceRemoteResourceRequest,
    access: LocalOwnerAccess,
) -> Result<WorkspaceRemoteResourceResult, &'static str> {
    request
        .validate()
        .map_err(|_| "remote.resource_request_invalid")?;
    if request.content_id != crate::remote_capability_adapter::SERVER_PIXEL_ROOM_CONTENT_ID {
        return Err("remote.resource_binding_invalid");
    }
    let required_capability = remote_pixel_room_resource_required_capability(&request.operation)?;
    let expected_effect =
        crate::remote_capability_adapter::remote_pixel_room_resource_effect(&request.operation)?;
    if request.effect != expected_effect {
        return Err("remote.resource_binding_invalid");
    }
    let now = ipc::unix_time_ms()?.max(1);
    let license = postgres.primary_server_public_license()?;
    if license.claims.workspace_id != request.workspace_id {
        return Err("remote.resource_binding_invalid");
    }
    let [page_client, conversation_client, pixel_room_client] = postgres
        .prepare_primary_server_operation_clients(identity, &license, 3)?
        .try_into()
        .map_err(|_| "server.database_connection_failed")?;
    identity
        .authenticated_interconnect_profile()?
        .ok_or("identity.authentication_required")?;
    let catalog =
        crate::workspace_page::server_content_catalog(components.catalog_snapshot()?.components);
    let (session, page, client) = read_local_owner_page(
        identity,
        postgres,
        &license,
        &catalog,
        page_client,
        now,
        access,
    )?;
    let idempotency = local_resource_idempotency(request)?;
    let adapters = RemoteCapabilityAdapterRegistry::new(
        PostgresForumStore::new(client),
        PostgresConversationStore::new(conversation_client),
        PostgresPixelRoomStore::new(pixel_room_client),
    )
    .with_pixel_room_publication(crate::personal_pixel_room::publication_provider(
        app.clone(),
    ))
    .with_pixel_room_appearance(crate::server_pixel_room_appearance::appearance_provider(
        app,
    ));
    let (data, _) = adapters.invoke_pixel_room_resource(
        &request.operation,
        &request.arguments,
        idempotency.as_ref(),
        RemoteCapabilitySession::from_established(
            &session,
            &request.workspace_id,
            &session.session_id,
        )?,
        &page,
        now,
    )?;
    let result = WorkspaceRemoteResourceResult {
        content_id: request.content_id.clone(),
        operation: request.operation.clone(),
        data,
    };
    result
        .validate()
        .map_err(|_| "remote.resource_response_invalid")?;
    record_successful_interaction_best_effort(
        postgres,
        adapters,
        &session.session_id,
        now,
        request.effect == RemoteRequestEffect::Mutation,
    );
    Ok(result)
}

pub(crate) fn with_owner_beichen_position_reservation<R>(
    app: &tauri::AppHandle,
    source: &yichen_server::PixelRoomPublishedWorld,
    mutation_id: &str,
    presence: yichen_contracts::ServerPixelRoomWorldPresenceDraft,
    replay: impl FnOnce() -> Result<
        Option<(R, Option<yichen_contracts::IdempotencyResultOrigin>)>,
        &'static str,
    >,
    write: impl FnOnce() -> Result<(R, Option<yichen_contracts::IdempotencyResultOrigin>), &'static str>,
) -> Result<(R, Option<yichen_contracts::IdempotencyResultOrigin>), &'static str> {
    with_native_beichen_position_reservation(app,source,mutation_id,presence,None,replay,write)
}

pub(crate) fn with_personal_beichen_position_reservation<R>(app:&tauri::AppHandle,source:&yichen_server::PixelRoomPublishedWorld,
    mutation_id:&str,presence:yichen_contracts::ServerPixelRoomWorldPresenceDraft,actor:&str,
    replay:impl FnOnce()->Result<Option<(R,Option<yichen_contracts::IdempotencyResultOrigin>)>,&'static str>,
    write:impl FnOnce()->Result<(R,Option<yichen_contracts::IdempotencyResultOrigin>),&'static str>)
    ->Result<(R,Option<yichen_contracts::IdempotencyResultOrigin>),&'static str>{
    with_native_beichen_position_reservation(app,source,mutation_id,presence,Some(actor),replay,write)
}

fn with_native_beichen_position_reservation<R>(app:&tauri::AppHandle,source:&yichen_server::PixelRoomPublishedWorld,
    mutation_id:&str,presence:yichen_contracts::ServerPixelRoomWorldPresenceDraft,personal_actor:Option<&str>,
    replay:impl FnOnce()->Result<Option<(R,Option<yichen_contracts::IdempotencyResultOrigin>)>,&'static str>,
    write:impl FnOnce()->Result<(R,Option<yichen_contracts::IdempotencyResultOrigin>),&'static str>)
    ->Result<(R,Option<yichen_contracts::IdempotencyResultOrigin>),&'static str>{
    use tauri::Manager;
    if !app
        .state::<crate::interconnect_runtime::DesktopInterconnectState>()
        .server_snapshot()?
        .enabled
    {
        return write();
    }
    let identity = app.state::<DesktopIdentityState>();
    let postgres = app.state::<DesktopPostgresState>();
    let now = ipc::unix_time_ms()?.max(1);
    let inspection =
        DesktopServerRuntimeMaterial::inspect_root_read_only(&postgres.primary_server_root(), now)?;
    if inspection.condition != DesktopServerRootCondition::Ready {
        return write();
    }
    let license = inspection
        .public_material
        .ok_or("server.runtime_material_invalid")?
        .license;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    if scope.native.owner_person_id != source.owner_person_id()
        || scope.profile.personal_workspace_id() != source.personal_workspace_id()
    {
        return Err("pixel_room.source_owner_mismatch");
    }
    let [page_client, room_client] = postgres
        .prepare_primary_server_operation_clients(&identity, &license, 2)?
        .try_into()
        .map_err(|_| "server.database_connection_failed")?;
    let components = app.state::<DesktopComponentState>();
    let catalog =
        crate::workspace_page::server_content_catalog(components.catalog_snapshot()?.components);
    let (session, _, mut page_client) = read_local_owner_page(
        &identity,
        &postgres,
        &license,
        &catalog,
        page_client,
        now,
        LocalOwnerAccess::NativeHost,
    )?;
    let shared: bool = page_client.query_one("SELECT EXISTS(SELECT 1 FROM yichen_server.workspace_content_exports WHERE workspace_id=$1 AND content_id='server.pixel_room' AND enabled)",
        &[&license.claims.workspace_id]).map_err(|_| "server.database_connection_failed")?.get(0);
    if !shared {
        return write();
    }
    let provider = crate::personal_pixel_room::publication_provider(app.clone());
    let captured=provider(source.owner_person_id())?;
    if captured.world.revision()!=source.revision(){return Err("pixel_room.revision_conflict");}
    let source=&captured.world;
    let store = PostgresPixelRoomStore::new(room_client)
        .with_snapshot_workspace_liveness()
        .with_owner_beichen_position_provider(std::sync::Arc::new(move |owner| {
            Ok(provider(owner)?.world.clone())
        }));
    let request = yichen_contracts::ServerPixelRoomWorldPresenceUpdateRequest {
        session: yichen_contracts::ServerPixelRoomSessionRequest {
            workspace_id: license.claims.workspace_id.clone(),
            session_id: session.session_id,
            member_id: session.member_id,
            session_policy_generation: session.policy_generation,
        },
        mutation_id: mutation_id.to_owned(),
        actor_kind: yichen_contracts::ServerPixelRoomWorldActorKind::Beichen,
        beichen_placement_intent: Some(
            yichen_contracts::ServerPixelRoomBeichenPlacementIntent::Command,
        ),
        view_id: ipc::random_hex(16)?,
        presence: Some(presence),
        updated_at_unix_ms: ipc::unix_time_ms()?.max(1),
    };
    identity.check_interconnect_scope(&scope)?;
    let result=if let Some(actor)=personal_actor{
        if let Some(result)=replay()?{return Ok(result);}
        store.with_personal_beichen_position_reservation(&request,source,actor,write)
    }else{store.with_owner_beichen_position_reservation_idempotent(&request,source,replay,write)};
    result
        .map_err(|error| match error {
            yichen_server::PixelRoomBeichenReservationError::Room(error) => {
                crate::remote_capability_adapter::map_pixel_room_error(error)
            }
            yichen_server::PixelRoomBeichenReservationError::Write(error) => error,
            yichen_server::PixelRoomBeichenReservationError::CommitOutcomeUnknown => {
                "pixel_room.beichen_command_outcome_unknown"
            }
        })
}

fn record_successful_interaction_best_effort(
    postgres: &DesktopPostgresState,
    adapters: RemoteCapabilityAdapterRegistry,
    session_id: &str,
    now_unix_ms: u64,
    force: bool,
) {
    if !postgres.should_record_local_owner_interaction(session_id, now_unix_ms, force) {
        return;
    }
    let Ok(client) = adapters.into_forum_store().into_client() else {
        return;
    };
    let _ =
        PostgresSessionStore::new(client).record_successful_interaction(session_id, now_unix_ms);
}

fn read_local_owner_page(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    license: &yichen_contracts::ServerLicense,
    catalog: &ServerWorkspaceContentCatalog,
    mut client: postgres::Client,
    now_unix_ms: u64,
    access: LocalOwnerAccess,
) -> Result<
    (
        ServerSessionEstablished,
        WorkspacePageDeclaration,
        postgres::Client,
    ),
    &'static str,
> {
    let mut refreshed_session = false;
    loop {
        let (session, verified_client) = match access {
            LocalOwnerAccess::NativeHost => postgres.establish_cached_local_owner_session(
                identity,
                client,
                license,
                now_unix_ms,
            )?,
            LocalOwnerAccess::ExistingProjection => postgres
                .establish_cached_existing_owner_session(identity, client, license, now_unix_ms)?,
        };
        let page_store =
            PostgresServerWorkspacePageStore::with_catalog(verified_client, catalog.clone());
        match page_store.page_for_session(&page_request(&session)) {
            Ok(page) => {
                let client = page_store
                    .into_client()
                    .map_err(|_| "server.local_workspace_page_unavailable")?;
                return Ok((session, page, client));
            }
            Err(error) => {
                let invalidates_session = local_page_error_invalidates_session(error.kind());
                if invalidates_session {
                    postgres.invalidate_local_owner_session(&session.session_id);
                }
                if refreshed_session || !invalidates_session {
                    return Err("server.local_workspace_page_unavailable");
                }
                client = page_store
                    .into_client()
                    .map_err(|_| "server.local_workspace_page_unavailable")?;
                refreshed_session = true;
            }
        }
    }
}

const fn local_page_error_invalidates_session(kind: ServerWorkspacePageErrorKind) -> bool {
    matches!(
        kind,
        ServerWorkspacePageErrorKind::NotFound
            | ServerWorkspacePageErrorKind::AccessDenied
            | ServerWorkspacePageErrorKind::StalePolicy
    )
}

fn page_request(session: &ServerSessionEstablished) -> ServerWorkspacePageRequest {
    ServerWorkspacePageRequest {
        workspace_id: session.workspace_id.clone(),
        session_id: session.session_id.clone(),
        member_id: session.member_id.clone(),
        session_policy_generation: session.policy_generation,
    }
}

fn local_idempotency(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<Option<IdempotencyContext>, &'static str> {
    if request.effect != RemoteRequestEffect::Mutation {
        return Ok(None);
    }
    let payload = serde_json::to_value(request).map_err(|_| "remote.capability_request_invalid")?;
    let fingerprint = lower_hex(&Sha256::digest(
        serde_json::to_vec(&payload).map_err(|_| "remote.capability_request_invalid")?,
    ));
    IdempotencyContext::new(
        request
            .idempotency_key
            .clone()
            .ok_or("remote.idempotency_required")?,
        fingerprint,
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .map(Some)
    .map_err(|_| "remote.idempotency_invalid")
}

fn local_resource_idempotency(
    request: &WorkspaceRemoteResourceRequest,
) -> Result<Option<IdempotencyContext>, &'static str> {
    if request.effect != RemoteRequestEffect::Mutation {
        return Ok(None);
    }
    let payload = serde_json::to_value(request).map_err(|_| "remote.resource_request_invalid")?;
    let fingerprint = lower_hex(&Sha256::digest(
        serde_json::to_vec(&payload).map_err(|_| "remote.resource_request_invalid")?,
    ));
    IdempotencyContext::new(
        request
            .idempotency_key
            .clone()
            .ok_or("remote.idempotency_required")?,
        fingerprint,
        WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
    )
    .map(Some)
    .map_err(|_| "remote.idempotency_invalid")
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<yichen_contracts::TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn succeeded<T>(
    trace: yichen_contracts::TraceContext,
    command_id: String,
    data: T,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    CommandResponseEnvelope::succeeded(trace, command_id, data)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn lower_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(DIGITS[usize::from(byte >> 4)] as char);
        encoded.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored_position_request() -> WorkspaceRemoteCapabilityInvokeRequest {
        WorkspaceRemoteCapabilityInvokeRequest { workspace_id: "a".repeat(32), content_id: "server.pixel_room".into(),
            action: LOCAL_STORED_BEICHEN_POSITION_ACTION.into(), effect: RemoteRequestEffect::ReadOnly,
            idempotency_key: None, arguments: serde_json::json!({"server_id":"b".repeat(32),"member_id":"c".repeat(32)}) }
    }

    #[test]
    fn stored_position_is_native_host_only_not_an_existing_projection_capability() {
        let request = stored_position_request();
        assert!(stored_position_arguments(&request, LocalOwnerAccess::NativeHost).is_ok());
        assert_eq!(stored_position_arguments(&request, LocalOwnerAccess::ExistingProjection).err(), Some("remote.capability_forbidden"));
    }

    #[test]
    fn stored_position_rejects_mutation_idempotency_and_wrong_content_before_database_access() {
        for changed in [0, 1, 2] {
            let mut request = stored_position_request();
            match changed {
                0 => request.effect = RemoteRequestEffect::Mutation,
                1 => request.idempotency_key = Some("d".repeat(32)),
                _ => request.content_id = "server.conversation".into(),
            }
            assert_eq!(stored_position_arguments(&request, LocalOwnerAccess::NativeHost).err(), Some("remote.capability_forbidden"));
        }
    }

    #[test]
    fn stored_position_arguments_are_closed_exact_server_and_member_ids() {
        for arguments in [serde_json::json!({"server_id":"b".repeat(32),"member_id":"c".repeat(32),"initialize":true}),
            serde_json::json!({"server_id":"B".repeat(32),"member_id":"c".repeat(32)}),
            serde_json::json!({"server_id":"b".repeat(32)}), serde_json::json!({"server_id":"b".repeat(32),"member_id":"other"})] {
            let mut request = stored_position_request(); request.arguments = arguments;
            assert_eq!(stored_position_arguments(&request, LocalOwnerAccess::NativeHost).err(), Some("remote.capability_request_invalid"));
        }
    }

    #[test]
    fn only_authorization_session_errors_invalidate_the_local_owner_session() {
        for kind in [
            ServerWorkspacePageErrorKind::NotFound,
            ServerWorkspacePageErrorKind::AccessDenied,
            ServerWorkspacePageErrorKind::StalePolicy,
        ] {
            assert!(local_page_error_invalidates_session(kind));
        }
        for kind in [
            ServerWorkspacePageErrorKind::InvalidInput,
            ServerWorkspacePageErrorKind::Unavailable,
            ServerWorkspacePageErrorKind::DatabaseFailure,
            ServerWorkspacePageErrorKind::CorruptRecord,
        ] {
            assert!(!local_page_error_invalidates_session(kind));
        }
    }
}
