//! Source-aware Server projection on the original fixed native member session.
//! The authenticated control preflight precedes every byte admission; a PNG
//! never travels through the remote JSON resource channel.
use super::*;
use serde::Deserialize;
use yichen_contracts::{PdiSoftwareSourceRefV1, PersonalAppearanceTransferBinding};
use crate::pixel_ai_appearance_cache::PersonalAppearanceManifest;

pub(crate) fn handles(resource:&WorkspaceRemoteResourceRequest)->bool{
    resource.content_id==crate::remote_capability_adapter::SERVER_PIXEL_ROOM_CONTENT_ID
        &&crate::personal_pixel_room::is_personal_appearance_read(&resource.operation)
}

pub(crate) fn invoke(identity:&DesktopIdentityState,runtime:&DesktopInterconnectState,
    known:&KnownWorkspaceConnection,scope:&AuthenticatedInterconnectScope,resource:&WorkspaceRemoteResourceRequest)
    ->Result<KnownServerResourceInvocation,&'static str>{
    if !handles(resource)||resource.effect!=RemoteRequestEffect::ReadOnly||resource.idempotency_key.is_some(){
        return Err("remote.resource_binding_invalid");
    }
    let source:PdiSoftwareSourceRefV1=serde_json::from_value(resource.arguments["source_ref"].clone())
        .map_err(|_|"remote.capability_arguments_invalid")?;
    source.validate().map_err(|_|"remote.capability_arguments_invalid")?;
    let _work=runtime.register_owned_source_work()?;
    let (known,session,license,pinned,projection)=capture(identity,runtime,known,scope)?;
    let pinned=Arc::new(pinned);
    let selector=crate::workspace_connections::LocatorAccountSelector::ServerMember(
        session.member_id.clone().ok_or("remote.authentication_binding_invalid")?);
    let locator=super::super::target_locator::resolve_server(scope,&license,Some(&selector))?;
    let commit_current=||{
        if runtime.keepalive_stopped.load(Ordering::Acquire){return Err("interconnect.runtime_stopped");}
        let current=runtime.client_sessions.try_cached(&known.workspace_id,&scope.native.owner_person_id,
            &scope.native.device_id,&license.claims.tls_certificate_sha256,ipc::unix_time_ms()?)?;
        if current.as_ref()!=Some(&session){return Err("remote.request_context_changed");}Ok(())
    };
    let current=||{
        identity.check_interconnect_scope(scope)?;
        if WorkspaceConnectionStore::load(&scope.profile)?.iter().find(|row|row.workspace_id==known.workspace_id)!=Some(&known)
            ||super::super::target_locator::resolve_server(scope,&license,Some(&selector))?!=locator{
            return Err("remote.request_context_changed");
        }commit_current()
    };
    current()?;
    let endpoint=std::cell::Cell::new(None);
    let mut exchange=|request:&RemoteRequestEnvelope<Value>|->Result<Value,(&'static str,bool)>{
        validate_fixed_request(request,&session,&source).map_err(|code|(code,false))?;
        current().map_err(|code|(code,false))?;
        let mut connection=super::super::control_pool_adapter::checkout(identity,runtime,scope,&pinned,&license,&session,
            yichen_interconnect::ControlLane::Control).map_err(|code|(code,false))?;
        let actual=connection.peer_addr();
        if endpoint.get().is_some_and(|original|original!=actual){return Err(("remote.request_context_changed",false));}
        endpoint.set(Some(actual));
        current().map_err(|code|(code,false))?;
        let mutation=request.effect==RemoteRequestEffect::Mutation;
        let result=exchange_raw(&mut connection,RemoteWireRequest::Session {request:Box::new(request.clone())})
            .map_err(|code|(code,mutation)).and_then(|wire|bound_result(request,wire));
        if result.is_ok(){
            current().map_err(|code|(code,mutation))?;
            connection.finish_success();
            // Original cache observability does not replace the fixed session.
            let _=runtime.mark_remote_session_success(&session,ipc::unix_time_ms().map_err(|code|(code,mutation))?);
        }
        result
    };
    let describe=WorkspaceRemoteResourceRequest {workspace_id:known.workspace_id.clone(),content_id:resource.content_id.clone(),
        operation:crate::personal_pixel_room::PERSONAL_DESCRIBE.into(),effect:RemoteRequestEffect::ReadOnly,idempotency_key:None,
        arguments:json!({"source_ref":source})};
    let preflight=exchange(&resource_request(&describe,&session)?).map_err(flatten)?;
    let result:WorkspaceRemoteResourceResult=serde_json::from_value(preflight).map_err(|_|"remote.response_binding_invalid")?;
    if result.content_id!=describe.content_id||result.operation!=describe.operation{return Err("remote.response_binding_invalid");}
    // The license has a server/workspace key, not a personal Host key. This
    // bound, pinned resource response is the original publisher of that tuple.
    let host:yichen_contracts::PdiHostSourceRefV1=serde_json::from_value(result.data["host_source_ref"].clone())
        .map_err(|_|"remote.response_binding_invalid")?;
    let actual_endpoint=endpoint.get().ok_or("remote.response_binding_invalid")?;
    let native=NativePersonalAppearanceClientCapture::from_server_native(scope.clone(),session.clone(),actual_endpoint,pinned.clone(),
        &source,result.data.clone())?;
    let cache=crate::server_pixel_room_appearance::cache_for_profile(&scope.profile)?;
    let version=result.data["content_version"].as_str().ok_or("pixel_room.appearance_not_published")?;
    let manifest=match cache.personal_manifest(&host,&source,version){
        Ok(manifest)=>manifest,
        Err("pixel_room.appearance_not_published")=>{
            let manifest=fetch_personal_manifest(&native,&source,&mut exchange,&current).map_err(flatten)?;
            current()?;cache.install_personal_manifest(&host,&manifest,false)?;manifest
        }
        Err(code)=>return Err(code),
    };
    manifest.validate()?;
    let data=project_resource(runtime,scope,resource,&native,&host,&manifest,&cache,&mut exchange,&current,&commit_current)?;
    current()?;
    Ok(KnownServerResourceInvocation {resource_result:Ok(WorkspaceRemoteResourceResult {
        content_id:resource.content_id.clone(),operation:resource.operation.clone(),data}),projection_update:projection})
}

#[allow(clippy::too_many_arguments)]
fn project_resource(runtime:&DesktopInterconnectState,scope:&AuthenticatedInterconnectScope,resource:&WorkspaceRemoteResourceRequest,
    native:&NativePersonalAppearanceClientCapture,host:&yichen_contracts::PdiHostSourceRefV1,manifest:&PersonalAppearanceManifest,
    cache:&crate::pixel_ai_appearance_cache::AppearanceCache,
    exchange:&mut dyn FnMut(&RemoteRequestEnvelope<Value>)->Result<Value,(&'static str,bool)>,
    current:&(dyn Fn()->Result<(),&'static str>+Send+Sync),commit_current:&(dyn Fn()->Result<(),&'static str>+Send+Sync))
    ->Result<Value,&'static str>{
    let args=&resource.arguments;
    match resource.operation.as_str(){
        crate::personal_pixel_room::PERSONAL_DESCRIBE=>{
            let _:crate::personal_pixel_room::PersonalAppearanceSourceRead=serde_json::from_value(args.clone())
                .map_err(|_|"remote.capability_arguments_invalid")?;
            let mut value=manifest.describe(0)?;value["host_source_ref"]=serde_json::to_value(host).map_err(|_|"remote.response_invalid")?;Ok(value)
        }
        crate::personal_pixel_room::PERSONAL_MANIFEST_READ=>{
            #[derive(Deserialize)]#[serde(deny_unknown_fields)]
            struct Read{source_ref:PdiSoftwareSourceRefV1,content_version:String,byte_offset:usize,max_bytes:usize,known_version:Option<String>}
            let read:Read=serde_json::from_value(args.clone()).map_err(|_|"remote.capability_arguments_invalid")?;
            if read.source_ref!=manifest.source_ref||read.content_version!=manifest.content_version{return Err("pixel_room.appearance_version_conflict");}
            manifest.read_fragment(read.byte_offset,read.max_bytes,read.known_version.as_deref())
        }
        crate::personal_pixel_room::PERSONAL_ASSET_READ=>{
            let read:crate::personal_pixel_room::PersonalAppearanceAssetRead=serde_json::from_value(args.clone())
                .map_err(|_|"remote.capability_arguments_invalid")?;
            if read.content_version!=manifest.content_version{return Err("pixel_room.appearance_version_conflict");}
            let binding=PersonalAppearanceTransferBinding {host_source_ref:host.clone(),source_ref:manifest.source_ref.clone(),
                content_version:manifest.content_version.clone(),asset:manifest.assets.iter().find(|row|row.asset_id==read.asset_id)
                    .cloned().ok_or("remote.resource_not_found")?};
            if read.byte_offset>binding.asset.byte_length||read.max_bytes==0
                ||read.max_bytes as usize>crate::pixel_ai_appearance_cache::PART_BYTES{return Err("remote.capability_arguments_invalid");}
            let cached=match cache.personal_verified_blob(&binding){Ok(_)=>true,Err("pixel_room.appearance_upload_incomplete")=>false,Err(code)=>return Err(code)};
            let operation=super::super::transfer_host_runtime::operation_digest(&("personal-appearance-receive.v1",&binding,
                &scope.native.personal_workspace_id,&scope.native.device_id)).map_err(super::super::transfer_host_runtime::control_error)?;
            let pending=cache.personal_receiver_intake(&scope.native.personal_workspace_id,&resource.workspace_id,&operation)
                .map_err(super::super::transfer_host_runtime::control_error)?.is_some();
            if !cached||pending&&read.byte_offset==0{download_personal_asset(&runtime.app_handle()?,native,manifest,&read.asset_id,exchange,current,commit_current).map_err(flatten)?;}
            current()?;
            let app=runtime.app_handle()?;
            let identity=app.state::<DesktopIdentityState>();
            let _native=identity.enter_interconnect_commit(scope)?;commit_current()?;
            let range=if read.known_sha256.as_deref()==Some(&binding.asset.sha256){Value::Null}
                else{cache.personal_blob_range(&binding,read.byte_offset,read.max_bytes)?};
            Ok(json!({"source_ref":manifest.source_ref,"content_version":manifest.content_version,"asset_id":binding.asset.asset_id,
                "sha256":binding.asset.sha256,"byte_length":binding.asset.byte_length,"cached":read.known_sha256.as_deref()==Some(&binding.asset.sha256),
                "range":range,"cache_hit":cached}))
        }
        _=>Err("remote.unsupported_operation"),
    }
}

fn capture(identity:&DesktopIdentityState,runtime:&DesktopInterconnectState,known:&KnownWorkspaceConnection,scope:&AuthenticatedInterconnectScope)
    ->Result<(KnownWorkspaceConnection,RemoteAuthenticatedSession,ServerLicense,PinnedServerCertificate,Option<KnownServerProjection>),&'static str>{
    identity.check_interconnect_scope(scope)?;
    let gate=runtime.remote_authentication_gate(&known.workspace_id,&scope.native.owner_person_id,&scope.native.device_id)?;
    let authentication=gate.lock().map_err(|_|"remote.session_cache_unavailable")?;
    if WorkspaceConnectionStore::load(&scope.profile)?.iter().find(|row|row.workspace_id==known.workspace_id)!=Some(known){return Err("remote.request_context_changed");}
    let WorkspaceInvitation::Server {server_license}=decode_invitation_code(&known.invitation_code).map_err(|_|"workspace.invitation_invalid")?
        else{return Err("workspace.invitation_target_mismatch");};
    if known.workspace_id!=server_license.claims.workspace_id||known.server_id.as_deref()!=Some(server_license.claims.server_id.as_str()){return Err("workspace.invitation_target_mismatch");}
    let pinned=yichen_interconnect::verify_known_server_license(&server_license).map_err(|_|"server.invitation_invalid")?;
    let cached=runtime.cached_remote_session(&known.workspace_id,&scope.native.owner_person_id,&scope.native.device_id,
        &server_license.claims.tls_certificate_sha256,ipc::unix_time_ms()?)?.filter(|session|cached_server_session_matches(known,session));
    let (current,session,projection)=if let Some(session)=cached{(known.clone(),session,None)}else{
        let update=authenticate_known_workspace_scoped_with_locator(identity,runtime,known,scope,None)?;
        commit_authenticated_connection(identity,runtime,scope,Some(known),update.updated_connection.clone(),update.selected_locator.as_ref())?;
        let session=runtime.cached_remote_session(&known.workspace_id,&scope.native.owner_person_id,&scope.native.device_id,
            &server_license.claims.tls_certificate_sha256,ipc::unix_time_ms()?)?.filter(|session|cached_server_session_matches(&update.updated_connection,session))
            .ok_or("server.account_login_required")?;
        (update.updated_connection.clone(),session,Some(update))
    };
    drop(authentication);
    if !session.granted_capabilities.iter().any(|value|value=="pixel_room.asset.read"){return Err("remote.resource_forbidden");}
    Ok((current,session,server_license,pinned,projection))
}
fn resource_request(resource:&WorkspaceRemoteResourceRequest,session:&RemoteAuthenticatedSession)->Result<RemoteRequestEnvelope<Value>,&'static str>{
    Ok(RemoteRequestEnvelope {protocol_version:REMOTE_PROTOCOL_CURRENT_VERSION,trace:TraceContext::root(ipc::random_hex(16)?,ipc::random_hex(8)?)
        .map_err(|_|"remote.trace_unavailable")?,request_id:ipc::random_hex(16)?,workspace_id:session.workspace_id.clone(),
        scope:RemoteRequestScope::Session {session_id:session.session_id.clone()},operation:WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION.into(),
        effect:RemoteRequestEffect::ReadOnly,client_time_unix_ms:ipc::unix_time_ms()?,payload:serde_json::to_value(resource).map_err(|_|"remote.resource_request_invalid")?,idempotency:None})
}
fn validate_fixed_request(request:&RemoteRequestEnvelope<Value>,session:&RemoteAuthenticatedSession,source:&PdiSoftwareSourceRefV1)->Result<(),&'static str>{
    request.validate().map_err(|_|"remote.request_invalid")?;request.validate_wire_size().map_err(|_|"remote.request_too_large")?;
    if request.workspace_id!=session.workspace_id||!matches!(&request.scope,RemoteRequestScope::Session {session_id} if session_id==&session.session_id){return Err("remote.request_context_changed");}
    if request.operation==yichen_contracts::TRANSFER_MANAGEMENT_OPERATION{
        let action:Action=serde_json::from_value(request.payload.clone()).map_err(|_|"transfer.invalid_request")?;action.validate().map_err(|_|"transfer.invalid_request")?;
        if let Action::Enqueue {request:enqueue}=&action{
            if !matches!(&enqueue.resource,TransferResourceRequest::PersonalAppearanceDownload {source_ref,..} if source_ref==source){return Err("transfer.denied");}
        }
        let (effect,key)=yichen_interconnect::client::transfer_effect_and_key(&action);
        if request.effect!=effect||request.idempotency.as_ref().map(|value|value.key.as_str())!=key{return Err("transfer.invalid_request");}
    }else if request.operation==WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION{
        let resource:WorkspaceRemoteResourceRequest=serde_json::from_value(request.payload.clone()).map_err(|_|"remote.resource_request_invalid")?;
        resource.validate().map_err(|_|"remote.resource_request_invalid")?;
        if !handles(&resource)||resource.workspace_id!=session.workspace_id||resource.effect!=RemoteRequestEffect::ReadOnly
            ||resource.idempotency_key.is_some()||request.effect!=RemoteRequestEffect::ReadOnly||request.idempotency.is_some()
            ||serde_json::from_value::<PdiSoftwareSourceRefV1>(resource.arguments["source_ref"].clone()).ok().as_ref()!=Some(source){return Err("remote.resource_binding_invalid");}
    }else{return Err("remote.unsupported_operation");}Ok(())
}
fn bound_result(request:&RemoteRequestEnvelope<Value>,wire:RemoteWireResponse)->Result<Value,(&'static str,bool)>{
    let mutation=request.effect==RemoteRequestEffect::Mutation;
    let response=match wire{RemoteWireResponse::Session {response}=>response,RemoteWireResponse::Failure {error}=>return Err((map_remote_failure(&error.code),false)),
        _=>return Err(("remote.response_invalid",mutation))};
    if response.validate().is_err()||response.request_id!=request.request_id
        ||response.idempotency.as_ref().map(|value|value.key.as_str())!=request.idempotency.as_ref().map(|value|value.key.as_str()){
        return Err(("remote.response_binding_invalid",mutation));
    }
    match response.outcome{RemoteResponseOutcome::Succeeded {data}=>Ok(data),RemoteResponseOutcome::Failed {error}=>Err((map_remote_failure(&error.code),false))}
}
fn flatten((code,unknown):(&'static str,bool))->&'static str{if unknown{"transfer.effect_uncertain"}else{code}}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn personal_server_consumer_fixed_session_and_effect_do_not_follow_response_or_replay(){
        let session=RemoteAuthenticatedSession {schema_version:yichen_contracts::REMOTE_AUTH_SESSION_SCHEMA_VERSION,session_id:"1".repeat(32),
            kind:RemoteAuthenticatedSessionKind::ServerMember,server_id:Some("2".repeat(32)),workspace_id:"3".repeat(32),person_id:"4".repeat(64),device_id:"5".repeat(32),
            member_id:Some("6".repeat(32)),granted_capabilities:vec!["pixel_room.asset.read".into()],policy_generation:7,created_at_unix_ms:1,idle_expires_at_unix_ms:100,expires_at_unix_ms:100};
        let source=PdiSoftwareSourceRefV1 {person_id:"a".repeat(64),device_id:"b".repeat(32),source_workspace_id:"full-original-source".into(),software_id:"beichen".into()};
        let resource=WorkspaceRemoteResourceRequest {workspace_id:session.workspace_id.clone(),content_id:"server.pixel_room".into(),operation:crate::personal_pixel_room::PERSONAL_DESCRIBE.into(),
            effect:RemoteRequestEffect::ReadOnly,idempotency_key:None,arguments:json!({"source_ref":source})};
        let request=resource_request(&resource,&session).unwrap();validate_fixed_request(&request,&session,&source).unwrap();
        let mut wrong=request.clone();wrong.scope=RemoteRequestScope::Session {session_id:"7".repeat(32)};assert!(validate_fixed_request(&wrong,&session,&source).is_err());
        let mut wrong=request.clone();wrong.payload["arguments"]["source_ref"]["source_workspace_id"]="different-source".into();assert!(validate_fixed_request(&wrong,&session,&source).is_err());
        let response=RemoteWireResponse::Session {response:Box::new(RemoteResponseEnvelope {protocol_version:request.protocol_version,trace:request.trace.clone(),request_id:"different-request".into(),
            server_time_unix_ms:2,outcome:RemoteResponseOutcome::Succeeded {data:Value::Null},idempotency:None})};
        assert_eq!(bound_result(&request,response).unwrap_err(),("remote.response_binding_invalid",false));
        let mut mutation=request;mutation.effect=RemoteRequestEffect::Mutation;
        let malformed=RemoteWireResponse::Session {response:Box::new(RemoteResponseEnvelope {protocol_version:mutation.protocol_version,trace:mutation.trace.clone(),
            request_id:"different-request".into(),server_time_unix_ms:2,outcome:RemoteResponseOutcome::Succeeded {data:Value::Null},idempotency:None})};
        assert_eq!(bound_result(&mutation,malformed).unwrap_err(),("remote.response_binding_invalid",true));
    }
}
