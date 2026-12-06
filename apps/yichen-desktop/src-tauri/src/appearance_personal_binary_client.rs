//! Windows Personal publisher over the original authenticated PDI transport,
//! original UploadCursor, scheduler and pinned H2 client. No transfer queue.
use super::*;
use yichen_contracts::{PdiHostSourceRefV1,PdiSoftwareSourceRefV1,PersonalAppearanceTransferBinding,
    PersonalAppearanceTransferAsset,RemoteAuthenticatedSession,RemoteRequestEnvelope,RemoteRequestEffect,
    RemoteRequestScope,TraceContext,IdempotencyContext,REMOTE_PROTOCOL_CURRENT_VERSION};
use yichen_interconnect::client::{PersonalAppearanceTransferExpectation,personal_appearance_transfer_request,
    decode_personal_appearance_transfer_response};
use yichen_interconnect::PinnedServerCertificate;
use crate::pixel_ai_appearance_cache::PersonalAppearanceManifest;

#[path = "appearance_personal_download_client.rs"]
mod download;
pub(crate) use download::{download_personal_asset,fetch_personal_manifest};

/// Native-only capture. The caller takes all fields from the same original
/// verified target/authentication, never a response or browser selector.
pub(crate) struct NativePersonalAppearanceClientCapture {
    scope:AuthenticatedInterconnectScope,host:PdiHostSourceRefV1,session:RemoteAuthenticatedSession,
    endpoint:SocketAddr,pinned:Arc<PinnedServerCertificate>,
    server:Option<(AuthenticatedTransferContext,Value)>,
}
impl NativePersonalAppearanceClientCapture {
    pub(crate) fn conversation_media_capture(&self)->Result<super::super::conversation_media_binary_client::NativeConversationMediaClientCapture,&'static str>{
        if self.server.is_some(){return Err("transfer.denied");}
        super::super::conversation_media_binary_client::NativeConversationMediaClientCapture::from_native(
            self.scope.clone(),self.host.clone(),self.session.clone(),self.endpoint,self.pinned.clone())
    }
    pub(crate) fn from_native(scope:AuthenticatedInterconnectScope,host:PdiHostSourceRefV1,
        session:RemoteAuthenticatedSession,endpoint:SocketAddr,pinned:PinnedServerCertificate)->Result<Self,&'static str>{
        let own=PdiSoftwareSourceRefV1 {person_id:scope.native.owner_person_id.clone(),device_id:scope.native.device_id.clone(),
            source_workspace_id:scope.native.personal_workspace_id.clone(),software_id:"beichen".into()};
        PersonalAppearanceTransferBinding::context_from_session(&host,&own,&session,ipc::unix_time_ms()?)
            .map_err(|_|"remote.request_context_changed")?;
        if session.person_id!=scope.native.owner_person_id||session.device_id!=scope.native.device_id {
            return Err("remote.request_context_changed");
        }
        Ok(Self{scope,host,session,endpoint,pinned:Arc::new(pinned),server:None})
    }
    /// `preflight` is read on the original fixed, pinned authenticated Server
    /// resource channel before Enqueue. It is never a transfer reply or input
    /// from the browser. This capture itself grants no Server/PDI permission.
    pub(crate) fn from_server_native(scope:AuthenticatedInterconnectScope,session:RemoteAuthenticatedSession,
        endpoint:SocketAddr,pinned:Arc<PinnedServerCertificate>,source:&PdiSoftwareSourceRefV1,preflight:Value)->Result<Self,&'static str>{
        session.validate().map_err(|_|"remote.response_binding_invalid")?;
        let now=ipc::unix_time_ms()?;
        if now>=session.expires_at_unix_ms||now>=session.idle_expires_at_unix_ms{return Err("remote.session_expired");}
        let (host,context)=download::server_preflight(&preflight,source,&session,&scope.native.device_id)?;
        if session.person_id!=scope.native.owner_person_id||session.device_id!=scope.native.device_id{return Err("remote.request_context_changed");}
        Ok(Self {scope,host,session,endpoint,pinned,server:Some((context,preflight))})
    }
    fn context(&self,source:&PdiSoftwareSourceRefV1)->Result<AuthenticatedTransferContext,&'static str>{
        if let Some((context,preflight))=&self.server{
            check_source_echo(preflight,source)?;return Ok(context.clone());
        }
        PersonalAppearanceTransferBinding::context_from_session(&self.host,source,&self.session,ipc::unix_time_ms()?)
            .map_err(|_|"remote.request_context_changed")
    }
    fn own(&self)->PdiSoftwareSourceRefV1 {PdiSoftwareSourceRefV1 {person_id:self.scope.native.owner_person_id.clone(),
        device_id:self.scope.native.device_id.clone(),source_workspace_id:self.scope.native.personal_workspace_id.clone(),software_id:"beichen".into()}}
}

type Exchange<'a>=dyn FnMut(&RemoteRequestEnvelope<Value>)->Result<Value,(&'static str,bool)>+'a;

pub(crate) fn publish_selected_personal(app:&AppHandle,capture:&NativePersonalAppearanceClientCapture,
    exchange:&mut Exchange<'_>,current:&dyn Fn()->Result<(),&'static str>)->Result<Value,(&'static str,bool)>{
    publish(app,capture,exchange,current).map_err(|code|(code,matches!(code,"transfer.effect_uncertain"|"remote.mutation_effect_uncertain")))
}
fn publish(app:&AppHandle,capture:&NativePersonalAppearanceClientCapture,
    exchange:&mut Exchange<'_>,current:&dyn Fn()->Result<(),&'static str>)->Result<Value,&'static str>{
    if capture.server.is_some(){return Err("transfer.denied");}
    let identity=app.state::<DesktopIdentityState>();
    let runtime=app.state::<DesktopInterconnectState>();
    let scheduler=app.state::<super::super::transfer_host_runtime::DesktopTransferHostState>().scheduler();
    let selected=crate::personal_pixel_room::pixel_ai_appearance_for_profile(&capture.scope.profile,&capture.scope.native.owner_person_id)?;
    let check=||{current()?;current_selection(&identity,&capture.scope,&selected)};
    check()?;
    let assets=selected.asset_ids().iter().map(|id|selected.describe_personal_transfer_asset(id)).collect::<Result<Vec<_>,_>>()?;
    let manifest=PersonalAppearanceManifest {source_ref:capture.own(),content_version:selected.content_version.clone(),
        character:selected.character.clone(),assets};manifest.validate()?;
    let probe=metadata(capture,"pdi.appearance.own_probe",json!({"content_version":manifest.content_version}),exchange,&check)?;
    check_source_echo(&probe,&manifest.source_ref)?;
    let expected_version=match probe.get("content_version") {Some(Value::String(value))=>Some(value.clone()),Some(Value::Null)=>None,
        _=>return Err("remote.response_binding_invalid")};
    if probe.get("matches").and_then(Value::as_bool).ok_or("remote.response_binding_invalid")? {
        if expected_version.as_deref()!=Some(&manifest.content_version){return Err("remote.response_binding_invalid");}
        return Ok(probe);
    }
    let encoded=manifest.content_encoded()?;
    let mut fragments=Vec::new();let mut start=0;
    while start<encoded.len(){let mut end=(start+crate::pixel_ai_appearance_cache::PART_BYTES).min(encoded.len());
        while !encoded.is_char_boundary(end){end-=1;}fragments.push(&encoded[start..end]);start=end;}
    let mut missing=None;
    for (index,fragment) in fragments.iter().enumerate(){
        let response=metadata(capture,"pdi.appearance.publish.part",json!({"content_version":manifest.content_version,
            "part_index":index,"part_count":fragments.len(),"total_byte_length":encoded.len(),"fragment":fragment}),exchange,&check)?;
        check_source_echo(&response,&manifest.source_ref)?;
        if response["content_version"]!=manifest.content_version{return Err("remote.response_binding_invalid");}
        if response["complete"]==true {
            let values=response.get("missing_asset_ids").and_then(Value::as_array).ok_or("remote.response_binding_invalid")?;
            let mut ids=std::collections::BTreeSet::new();
            for value in values{let id=value.as_str().ok_or("remote.response_binding_invalid")?;
                if !manifest.assets.iter().any(|asset|asset.asset_id==id)||!ids.insert(id.to_owned()){return Err("transfer.effect_uncertain");}}
            missing=Some(ids);
        }else if response["complete"]!=false{return Err("remote.response_binding_invalid");}
    }
    let missing=missing.ok_or("transfer.effect_uncertain")?;
    for asset in manifest.assets.iter().filter(|asset|missing.contains(&asset.asset_id)){
        check()?;
        upload(app,&runtime,&scheduler,capture,selected.clone(),&manifest,asset,exchange,&check)?;
    }
    check()?;
    let committed=metadata(capture,"pdi.appearance.publish.commit",json!({"content_version":manifest.content_version,
        "expected_version":expected_version}),exchange,&check)?;
    check_source_echo(&committed,&manifest.source_ref)?;
    if committed["content_version"]!=manifest.content_version||committed["committed"]!=true {
        return Err("remote.response_binding_invalid");
    }
    Ok(committed)
}

fn upload(app:&AppHandle,runtime:&DesktopInterconnectState,scheduler:&SharedTransferScheduler,capture:&NativePersonalAppearanceClientCapture,
    selected:Arc<crate::personal_pixel_room::NativePixelAiAppearance>,manifest:&PersonalAppearanceManifest,asset:&PersonalAppearanceTransferAsset,
    exchange:&mut Exchange<'_>,current:&dyn Fn()->Result<(),&'static str>)->Result<(),&'static str>{
    let binding=PersonalAppearanceTransferBinding {host_source_ref:capture.host.clone(),source_ref:manifest.source_ref.clone(),
        content_version:manifest.content_version.clone(),asset:asset.clone()};
    let context=PersonalAppearanceTransferBinding::context_from_session(&capture.host,&binding.source_ref,&capture.session,ipc::unix_time_ms()?)
        .map_err(|_|"remote.request_context_changed")?;
    let operation=super::super::transfer_host_runtime::operation_digest(&("personal-appearance-publish.v1",&capture.host,&binding.source_ref,
        &capture.scope.native.personal_workspace_id,&binding.content_version,&asset.asset_id)).map_err(super::super::transfer_host_runtime::control_error)?;
    let enqueue=TransferEnqueueRequest {operation_id:operation,resource:TransferResourceRequest::PersonalAppearanceUpload {
        source_ref:binding.source_ref.clone(),content_version:binding.content_version.clone(),asset_id:asset.asset_id.clone(),
        source:binding.object().map_err(|_|"transfer.invalid_request")?},chunk_bytes:65_536};
    let expected=PersonalAppearanceTransferExpectation::from_enqueue(context,binding.clone(),&enqueue)?;
    let mut first=action(capture,&Action::Enqueue {request:enqueue},&expected,exchange,current)?;
    if let Response::Task {task,receipt,..}=&first {
        if task.state==UnifiedTransferState::Completed {return valid_receipt(receipt.as_ref(),asset);}
        if matches!(task.state,UnifiedTransferState::Committing|UnifiedTransferState::EffectUncertain) {
            return recover(capture,&expected,asset,exchange,current);
        }
        if task.state==UnifiedTransferState::Verifying {
            action(capture,&Action::FinishUpload {identity:task.identity.clone(),expected_revision:task.revision},&expected,exchange,current)?;
            return recover(capture,&expected,asset,exchange,current);
        }
        let recovery=upload_recovery_action(task)?;
        first=action(capture,&recovery,&expected,exchange,current)?;
    }
    let (ticket,descriptor)=match first {Response::Enqueued {binding,ticket,..}|Response::Ticket {binding,ticket}=>(ticket,binding.descriptor),
        _=>return Err("remote.response_binding_invalid")};
    let queried=action(capture,&Action::Query {identity:descriptor.identity.clone()},&expected,exchange,current)?;
    let Response::Task {task,..}=queried else{return Err("remote.response_binding_invalid");};
    let mut cursor=yichen_transfer::client::UploadCursor::from_verified_pages(&descriptor,task.revision,CoreLimits::default(),|after|{
        match action(capture,&Action::VerifiedRanges {identity:descriptor.identity.clone(),expected_revision:task.revision,
            after_offset:after,limit:256},&expected,exchange,current).map_err(|_|CoreError::SourceUnavailable)?{
            Response::VerifiedRanges {page}=>Ok(page),_=>Err(CoreError::InvalidContract)}
    }).map_err(super::super::transfer_host_runtime::control_error)?;
    let mut source=crate::server_pixel_room_appearance::NativePersonalAppearanceTransferSource::new(selected,binding)
        .map_err(super::super::transfer_host_runtime::control_error)?;
    let io=tokio::runtime::Builder::new_multi_thread().worker_threads(1).max_blocking_threads(2).enable_all().build()
        .map_err(|_|"transfer.storage_unavailable")?;
    let mut binary=io.block_on(BinaryDataClient::connect(capture.endpoint,&capture.pinned,BinaryDataLimits::default())).map_err(map_binary_error)?;
    let stopped=&runtime.keepalive_stopped;
    let scheduled=ScheduledTransfer {transfer_id:yichen_transfer::integrity::sha256(serde_json::to_vec(&descriptor.identity).map_err(|_|"transfer.invalid_request")?.as_slice()),
        source_id:descriptor.identity.source_id.clone(),principal_id:capture.scope.native.owner_person_id.clone(),class:TrafficClass::Bulk,quantum_bytes:descriptor.chunk_bytes};
    let result=(||{
        loop {
            current()?;
            let chunk={let _quantum=scheduler.acquire(scheduled.clone(),Instant::now()+Duration::from_secs(15),stopped)
                .map_err(super::super::transfer_host_runtime::control_error)?;
                cursor.read_next(&mut source).map_err(super::super::transfer_host_runtime::control_error)?};
            let Some(chunk)=chunk else{break;};
            current()?;
            if !chunk.already_verified {
                let range=BinaryRangeRequest {transfer_id:descriptor.identity.transfer_id.clone(),object:descriptor.sink.clone(),
                    direction:TransferDirection::Upload,offset:chunk.offset,length:chunk.bytes.len() as u32};
                let digest=io.block_on(binary.upload(ticket.bearer.expose(),&range,&chunk.bytes,&chunk.sha256)).map_err(map_binary_error)?;
                if digest!=chunk.sha256{return Err("transfer.integrity");}
            }
        }
        if cursor.completed_sha256().map_err(super::super::transfer_host_runtime::control_error)?!=asset.sha256{return Err("transfer.integrity");}
        current()?;
        let Response::Task {task,..}=action(capture,&Action::Query {identity:descriptor.identity.clone()},&expected,exchange,current)?
            else{return Err("remote.response_binding_invalid");};
        action(capture,&Action::FinishUpload {identity:descriptor.identity.clone(),expected_revision:task.revision},&expected,exchange,current)?;
        recover(capture,&expected,asset,exchange,current)
    })();
    let close=io.block_on(binary.close_until((Instant::now()+Duration::from_secs(5)).into())).map_err(map_binary_error);
    let _=app;
    result.and(close)
}

fn valid_receipt(receipt:Option<&yichen_contracts::TransferCommitReceipt>,asset:&PersonalAppearanceTransferAsset)->Result<(),&'static str>{
    let receipt=receipt.ok_or("transfer.effect_uncertain")?;
    if receipt.sha256!=asset.sha256||receipt.size_bytes!=asset.byte_length{return Err("transfer.integrity");}Ok(())
}
fn recover(capture:&NativePersonalAppearanceClientCapture,expected:&PersonalAppearanceTransferExpectation,asset:&PersonalAppearanceTransferAsset,
    exchange:&mut Exchange<'_>,current:&dyn Fn()->Result<(),&'static str>)->Result<(),&'static str>{
    let Response::Task {task,receipt,..}=action(capture,&Action::Query {identity:expected.descriptor.identity.clone()},expected,exchange,current)?
        else{return Err("remote.response_binding_invalid");};
    if task.state!=UnifiedTransferState::Completed{return Err("transfer.effect_uncertain");}valid_receipt(receipt.as_ref(),asset)
}
fn action(capture:&NativePersonalAppearanceClientCapture,action:&Action,expected:&PersonalAppearanceTransferExpectation,
    exchange:&mut Exchange<'_>,current:&dyn Fn()->Result<(),&'static str>)->Result<Response,&'static str>{
    current()?;
    let request=if capture.server.is_some(){yichen_interconnect::client::transfer_request(&capture.session.workspace_id,&capture.session.session_id,action,ipc::unix_time_ms()?)?}
        else{personal_appearance_transfer_request(&capture.host.source_workspace_id,&capture.session.session_id,action,ipc::unix_time_ms()?)?};
    let result=exchange(&request).map_err(exchange_error)?;
    current().map_err(|code|if request.effect==RemoteRequestEffect::Mutation {"transfer.effect_uncertain"}else{code})?;
    yichen_interconnect::client::transfer_mutation_result(
        decode_personal_appearance_transfer_response(result,action,expected,ipc::unix_time_ms()?),request.effect)
}
fn metadata(capture:&NativePersonalAppearanceClientCapture,operation:&str,payload:Value,exchange:&mut Exchange<'_>,
    current:&dyn Fn()->Result<(),&'static str>)->Result<Value,&'static str>{
    current()?;
    let request=metadata_request(capture,operation,payload)?;
    let value=exchange(&request).map_err(exchange_error)?;
    current().map_err(|code|if request.effect==RemoteRequestEffect::Mutation {"transfer.effect_uncertain"}else{code})?;
    metadata_reply(&value,&capture.own(),&request).map_err(exchange_error)?;
    Ok(value)
}
fn metadata_request(capture:&NativePersonalAppearanceClientCapture,operation:&str,payload:Value)->Result<RemoteRequestEnvelope<Value>,&'static str>{
    let (operation,payload)=if capture.server.is_some(){
        let operation=match operation{"pdi.appearance.describe"=>crate::personal_pixel_room::PERSONAL_DESCRIBE,
            "pdi.appearance.manifest.read"=>crate::personal_pixel_room::PERSONAL_MANIFEST_READ,_=>return Err("transfer.denied")};
        let resource=WorkspaceRemoteResourceRequest {workspace_id:capture.session.workspace_id.clone(),content_id:"server.pixel_room".into(),operation:operation.into(),
            effect:RemoteRequestEffect::ReadOnly,idempotency_key:None,arguments:payload};
        resource.validate().map_err(|_|"workspace.invalid_request")?;
        (yichen_contracts::WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,serde_json::to_value(resource).map_err(|_|"workspace.invalid_request")?)
    }else{(operation,payload)};
    let mutation=matches!(operation,"pdi.appearance.publish.part"|"pdi.appearance.publish.commit");
    let stable=canonical(&payload);
    let bytes=serde_json::to_vec(&stable).map_err(|_|"workspace.invalid_request")?;
    let fingerprint=crate::pixel_ai_appearance_cache::digest(&bytes);
    let request=RemoteRequestEnvelope {protocol_version:REMOTE_PROTOCOL_CURRENT_VERSION,trace:TraceContext::root(ipc::random_hex(16)?,ipc::random_hex(8)?)
        .map_err(|_|"remote.trace_unavailable")?,request_id:ipc::random_hex(16)?,workspace_id:capture.session.workspace_id.clone(),
        scope:RemoteRequestScope::Session {session_id:capture.session.session_id.clone()},operation:operation.into(),
        effect:if mutation {RemoteRequestEffect::Mutation}else{RemoteRequestEffect::ReadOnly},client_time_unix_ms:ipc::unix_time_ms()?,payload,
        idempotency:if mutation {Some(IdempotencyContext::new(fingerprint[..32].to_owned(),fingerprint,operation)
            .map_err(|_|"remote.idempotency_invalid")?)}else{None}};
    request.validate().map_err(|_|"workspace.invalid_request")?;
    request.validate_wire_size().map_err(|_|"remote.request_too_large")?;
    Ok(request)
}
fn exchange_error((code,unknown):(&'static str,bool))->&'static str{if unknown {"transfer.effect_uncertain"}else{code}}
fn canonical(value:&Value)->Value{match value{Value::Object(values)=>Value::Object(values.iter().map(|(key,value)|(key.clone(),canonical(value)))
    .collect::<std::collections::BTreeMap<_,_>>().into_iter().collect()),Value::Array(values)=>Value::Array(values.iter().map(canonical).collect()),value=>value.clone()}}
fn check_source_echo(value:&Value,source:&PdiSoftwareSourceRefV1)->Result<(),&'static str>{
    if serde_json::from_value::<PdiSoftwareSourceRefV1>(value.get("source_ref").cloned().ok_or("remote.response_binding_invalid")?)
        .map_err(|_|"remote.response_binding_invalid")?!=*source{return Err("remote.response_binding_invalid");}Ok(())
}

fn upload_recovery_action(task:&yichen_contracts::TransferTaskStatus)->Result<Action,&'static str>{
    match task.state{
        UnifiedTransferState::Queued|UnifiedTransferState::Admitted|UnifiedTransferState::Transferring=>Ok(Action::RenewTicket {identity:task.identity.clone()}),
        UnifiedTransferState::Disconnected=>Ok(Action::Resume {identity:task.identity.clone(),expected_revision:task.revision}),
        UnifiedTransferState::Paused=>Err("transfer.paused"),_=>Err("transfer.invalid_state"),
    }
}

fn validate_metadata_reply(value:&Value,source:&PdiSoftwareSourceRefV1,request:&RemoteRequestEnvelope<Value>)->Result<(),&'static str>{
    let invalid="remote.response_binding_invalid";
    check_source_echo(value,source)?;
    let fields=value.as_object().ok_or(invalid)?;
    let expected_version=request.payload["content_version"].as_str().ok_or(invalid)?;
    match request.operation.as_str(){
        "pdi.appearance.own_probe"=>{
            if fields.len()!=4||!fields.contains_key("matches")||!fields.contains_key("selection_revision"){return Err(invalid);}
            let version=match value.get("content_version"){Some(Value::Null)=>None,Some(Value::String(value))=>{
                yichen_contracts::validate_transfer_sha256(value).map_err(|_|invalid)?;Some(value.as_str())},_=>return Err(invalid)};
            if value["selection_revision"]!=value["content_version"]
                ||value["matches"].as_bool()!=Some(version==Some(expected_version)){return Err(invalid);}
        }
        "pdi.appearance.publish.part"=>{
            if fields.len()!=4||value["content_version"]!=expected_version||value["complete"].as_bool().is_none(){return Err(invalid);}
            let missing=value["missing_asset_ids"].as_array().ok_or(invalid)?;
            if missing.len()>yichen_server::PIXEL_AI_APPEARANCE_MAX_ASSETS{return Err(invalid);}
            let mut ids=std::collections::BTreeSet::new();
            for value in missing{let id=value.as_str().ok_or(invalid)?;
                if id.len()!=32||!id.bytes().all(|byte|byte.is_ascii_digit()||(b'a'..=b'f').contains(&byte))||!ids.insert(id){return Err(invalid);}}
            if value["complete"]==false&&!missing.is_empty(){return Err(invalid);}
        }
        "pdi.appearance.publish.commit"=>{
            if fields.len()!=4||value["content_version"]!=expected_version||value["selection_revision"]!=expected_version||value["committed"]!=true{return Err(invalid);}
        }
        _=>return Err(invalid),
    }Ok(())
}

fn metadata_reply(value:&Value,source:&PdiSoftwareSourceRefV1,request:&RemoteRequestEnvelope<Value>)->Result<(),(&'static str,bool)>{
    validate_metadata_reply(value,source,request).map_err(|code|(code,request.effect==RemoteRequestEffect::Mutation))
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn personal_upload_original_nonterminal_tasks_recover_by_resume_or_renew_never_reenqueue(){
        let mut task=yichen_contracts::TransferTaskStatus {identity:yichen_contracts::UnifiedTransferIdentity {protocol_version:1,
            source_id:"original-personal-source".into(),transfer_id:"original-task".into(),idempotency_key:"original-operation".into()},
            category:yichen_contracts::TransferTaskCategory::Appearance,direction:TransferDirection::Upload,state:UnifiedTransferState::Queued,
            total_bytes:42,verified_bytes:21,sent_bytes:21,accepted_sequence:1,revision:9,display_name:None,owner:None,can_cancel:false,error:None};
        for state in [UnifiedTransferState::Queued,UnifiedTransferState::Admitted,UnifiedTransferState::Transferring]{
            task.state=state;assert!(matches!(upload_recovery_action(&task).unwrap(),Action::RenewTicket {identity} if identity==task.identity));
        }
        task.state=UnifiedTransferState::Disconnected;
        assert!(matches!(upload_recovery_action(&task).unwrap(),Action::Resume {identity,expected_revision} if identity==task.identity&&expected_revision==9));
        task.state=UnifiedTransferState::Paused;assert_eq!(upload_recovery_action(&task).unwrap_err(),"transfer.paused");
        for state in [UnifiedTransferState::Committing,UnifiedTransferState::EffectUncertain,UnifiedTransferState::Completed,
            UnifiedTransferState::Cancelled,UnifiedTransferState::Revoked,UnifiedTransferState::Failed]{
            task.state=state;assert_eq!(upload_recovery_action(&task).unwrap_err(),"transfer.invalid_state");
        }
    }

    #[test]
    fn personal_metadata_malformed_read_reply_is_known_but_part_and_commit_are_unknown(){
        let source=PdiSoftwareSourceRefV1 {person_id:"a".repeat(64),device_id:"b".repeat(32),source_workspace_id:"original-workspace".into(),software_id:"beichen".into()};
        let action=Action::Query {identity:yichen_contracts::UnifiedTransferIdentity {protocol_version:1,source_id:"source".into(),transfer_id:"task".into(),idempotency_key:"op".into()}};
        let mut request=yichen_interconnect::client::personal_appearance_transfer_request("host-workspace","original-session",&action,100).unwrap();
        request.operation="pdi.appearance.own_probe".into();request.payload=json!({"content_version":"c".repeat(64)});
        let valid=json!({"source_ref":source,"content_version":null,"selection_revision":null,"matches":false});
        metadata_reply(&valid,&source,&request).unwrap();
        assert_eq!(metadata_reply(&json!({}),&source,&request).unwrap_err(),("remote.response_binding_invalid",false));
        request.operation="pdi.appearance.publish.part".into();request.effect=RemoteRequestEffect::Mutation;
        assert_eq!(metadata_reply(&json!({}),&source,&request).unwrap_err(),("remote.response_binding_invalid",true));
        let valid=json!({"source_ref":source,"content_version":"c".repeat(64),"complete":false,"missing_asset_ids":[]});
        metadata_reply(&valid,&source,&request).unwrap();
        request.operation="pdi.appearance.publish.commit".into();
        assert_eq!(metadata_reply(&json!({}),&source,&request).unwrap_err(),("remote.response_binding_invalid",true));
        let valid=json!({"source_ref":source,"content_version":"c".repeat(64),"selection_revision":"c".repeat(64),"committed":true});
        metadata_reply(&valid,&source,&request).unwrap();
        let mut forged=valid;forged["source_ref"]["source_workspace_id"]="other-workspace".into();
        assert_eq!(metadata_reply(&forged,&source,&request).unwrap_err(),("remote.response_binding_invalid",true));
    }
}
