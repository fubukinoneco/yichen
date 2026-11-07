//! Native Personal receiver over the same task, byte-range and dual-receipt
//! protocol. Cached metadata and blobs are projections, never source authority.
use super::*;
use crate::pixel_ai_appearance_cache::{AppearanceCache,AppearanceCommitFence,PersonalAppearanceReceiverIntake};
use yichen_transfer::core::{CommitRequest,TransferSink};

pub(crate) fn fetch_personal_manifest(capture:&NativePersonalAppearanceClientCapture,source_ref:&PdiSoftwareSourceRefV1,
    exchange:&mut Exchange<'_>,current:&dyn Fn()->Result<(),&'static str>)
    ->Result<PersonalAppearanceManifest,(&'static str,bool)>{
    fetch_manifest(capture,source_ref,exchange,current).map_err(|code|(code,false))
}
fn fetch_manifest(capture:&NativePersonalAppearanceClientCapture,source:&PdiSoftwareSourceRefV1,
    exchange:&mut Exchange<'_>,current:&dyn Fn()->Result<(),&'static str>)->Result<PersonalAppearanceManifest,&'static str>{
    capture.context(source)?;
    let describe=if let Some((_,preflight))=&capture.server{
        let mut value=preflight.clone();let fields=value.as_object_mut().ok_or("remote.response_binding_invalid")?;
        fields.remove("host_source_ref");fields.remove("original_server_transfer_context");value
    }else{read_metadata(capture,"pdi.appearance.describe",json!({"source_ref":source}),exchange,current)?};
    let (version,total)=manifest_descriptor(&describe,source)?;
    let cache=crate::server_pixel_room_appearance::cache_for_profile(&capture.scope.profile)?;
    match cache.personal_manifest(&capture.host,source,&version){
        Ok(manifest)=>{
            if manifest.content_encoded()?.len()!=total{return Err("remote.response_binding_invalid");}
            current()?;return Ok(manifest);
        }
        Err("pixel_room.appearance_not_published")=>{},Err(code)=>return Err(code),
    }
    let mut encoded=String::with_capacity(total);
    while encoded.len()<total {
        let offset=encoded.len();
        let value=read_metadata(capture,"pdi.appearance.manifest.read",json!({"source_ref":source,"content_version":version,
            "byte_offset":offset,"max_bytes":crate::pixel_ai_appearance_cache::PART_BYTES,"known_version":null}),exchange,current)?;
        append_manifest_fragment(&mut encoded,&value,source,&version,total)?;
    }
    let manifest=decode_manifest_content(source,&version,&encoded)?;
    current()?;Ok(manifest)
}
fn read_metadata(capture:&NativePersonalAppearanceClientCapture,operation:&str,payload:Value,exchange:&mut Exchange<'_>,
    current:&dyn Fn()->Result<(),&'static str>)->Result<Value,&'static str>{
    current()?;let request=metadata_request(capture,operation,payload)?;
    if request.effect!=RemoteRequestEffect::ReadOnly{return Err("workspace.invalid_request");}
    // These two operations cannot produce a mutation outcome, including on a
    // malformed reply. The original transport remains the sole session owner.
    let value=exchange(&request).map_err(|(code,_)|code)?;current()?;
    if capture.server.is_some(){
        let result:WorkspaceRemoteResourceResult=serde_json::from_value(value).map_err(|_|"remote.response_binding_invalid")?;
        let expected=if operation=="pdi.appearance.describe"{crate::personal_pixel_room::PERSONAL_DESCRIBE}else{crate::personal_pixel_room::PERSONAL_MANIFEST_READ};
        if result.content_id!="server.pixel_room"||result.operation!=expected{return Err("remote.response_binding_invalid");}Ok(result.data)
    }else{Ok(value)}
}
fn manifest_descriptor(value:&Value,source:&PdiSoftwareSourceRefV1)->Result<(String,usize),&'static str>{
    let invalid="remote.response_binding_invalid";check_source_echo(value,source)?;
    if value.as_object().is_none_or(|fields|fields.len()!=5){return Err(invalid);}
    let version=match value.get("content_version"){Some(Value::Null)=>{
        if value["selection_revision"]!=Value::Null||value["total_byte_length"]!=0{return Err(invalid);}
        return Err("pixel_room.appearance_not_published");
    },Some(Value::String(version))=>version,_=>return Err(invalid)};
    yichen_contracts::validate_transfer_sha256(version).map_err(|_|invalid)?;
    let length=value["total_byte_length"].as_u64().and_then(|value|usize::try_from(value).ok()).ok_or(invalid)?;
    if length==0||length>crate::pixel_ai_appearance_cache::MANIFEST_MAX_BYTES||value["selection_revision"]!=*version
        ||value["unique_uploaded_asset_bytes"].as_u64().is_none(){return Err(invalid);}
    Ok((version.clone(),length))
}
fn append_manifest_fragment(encoded:&mut String,value:&Value,source:&PdiSoftwareSourceRefV1,version:&str,total:usize)->Result<(),&'static str>{
    let invalid="remote.response_binding_invalid";check_source_echo(value,source)?;
    let fragment=value["fragment"].as_str().ok_or(invalid)?;
    let next=encoded.len().checked_add(fragment.len()).ok_or(invalid)?;
    if value.as_object().is_none_or(|fields|fields.len()!=9)||value["content_version"]!=version||value["selection_revision"]!=version
        ||value["total_byte_length"].as_u64()!=Some(total as u64)||value["byte_offset"].as_u64()!=Some(encoded.len() as u64)
        ||value["next_byte_offset"].as_u64()!=Some(next as u64)||value["cached"]!=false||fragment.is_empty()
        ||fragment.len()>crate::pixel_ai_appearance_cache::PART_BYTES||next>total||value["eof"].as_bool()!=Some(next==total){return Err(invalid);}
    encoded.push_str(fragment);Ok(())
}
fn decode_manifest_content(source:&PdiSoftwareSourceRefV1,version:&str,encoded:&str)->Result<PersonalAppearanceManifest,&'static str>{
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Content {character:Value,assets:Vec<PersonalAppearanceTransferAsset>}
    let content:Content=serde_json::from_str(encoded).map_err(|_|"remote.response_binding_invalid")?;
    let manifest=PersonalAppearanceManifest {source_ref:source.clone(),content_version:version.into(),character:content.character,assets:content.assets};
    manifest.validate().map_err(|_|"remote.response_binding_invalid")?;Ok(manifest)
}

struct NativeReceiverGuard<'a>{app:AppHandle,scope:AuthenticatedInterconnectScope,descriptor:UnifiedTransferDescriptor,
    context:AuthenticatedTransferContext,current:&'a(dyn Fn()->Result<(),&'static str>+Send+Sync),
    commit_current:&'a(dyn Fn()->Result<(),&'static str>+Send+Sync)}
impl NativeReceiverGuard<'_>{
    fn exact(&self,context:&AuthenticatedTransferContext,descriptor:&UnifiedTransferDescriptor)->Result<(),CoreError>{
        if context!=&self.context||descriptor!=&self.descriptor{return Err(CoreError::Conflict);}Ok(())
    }
}
impl AuthorizationGuard for NativeReceiverGuard<'_>{
    fn authorize(&self,context:&AuthenticatedTransferContext,descriptor:&UnifiedTransferDescriptor,_:AuthorizationPoint)->Result<(),CoreError>{
        self.exact(context,descriptor)?;(self.current)().map_err(|_|CoreError::Revoked)?;
        self.app.state::<DesktopIdentityState>().check_interconnect_scope(&self.scope).map_err(|_|CoreError::Revoked)
    }
}
impl AppearanceCommitFence for NativeReceiverGuard<'_>{
    fn with_commit(&self,context:&AuthenticatedTransferContext,descriptor:&UnifiedTransferDescriptor,
        effect:&mut dyn FnMut()->Result<yichen_contracts::TransferCommitReceipt,CoreError>)->Result<yichen_contracts::TransferCommitReceipt,CoreError>{
        self.exact(context,descriptor)?;(self.current)().map_err(|_|CoreError::Revoked)?;
        let identity=self.app.state::<DesktopIdentityState>();
        let _native=identity.enter_interconnect_commit(&self.scope).map_err(|_|CoreError::Revoked)?;
        (self.commit_current)().map_err(|_|CoreError::Revoked)?;
        let result=effect()?;
        (self.commit_current)().map_err(|_|CoreError::EffectUncertain)?;Ok(result)
    }
}

pub(crate) fn download_personal_asset(app:&AppHandle,capture:&NativePersonalAppearanceClientCapture,
    manifest:&PersonalAppearanceManifest,asset_id:&str,exchange:&mut Exchange<'_>,
    current:&(dyn Fn()->Result<(),&'static str>+Send+Sync),commit_current:&(dyn Fn()->Result<(),&'static str>+Send+Sync))
    ->Result<PersonalAppearanceTransferBinding,(&'static str,bool)>{
    let accepted=std::cell::Cell::new(false);
    download(app,capture,manifest,asset_id,exchange,current,commit_current,&accepted)
        .map_err(|code|(code,accepted.get()||matches!(code,"transfer.effect_uncertain"|"remote.mutation_effect_uncertain")))
}
fn download(app:&AppHandle,capture:&NativePersonalAppearanceClientCapture,manifest:&PersonalAppearanceManifest,asset_id:&str,
    exchange:&mut Exchange<'_>,current:&(dyn Fn()->Result<(),&'static str>+Send+Sync),
    commit_current:&(dyn Fn()->Result<(),&'static str>+Send+Sync),accepted:&std::cell::Cell<bool>)->Result<PersonalAppearanceTransferBinding,&'static str>{
    current()?;manifest.validate()?;
    let binding=PersonalAppearanceTransferBinding {host_source_ref:capture.host.clone(),source_ref:manifest.source_ref.clone(),
        content_version:manifest.content_version.clone(),asset:manifest.assets.iter().find(|asset|asset.asset_id==asset_id)
            .cloned().ok_or("transfer.invalid_request")?};binding.validate().map_err(|_|"transfer.invalid_request")?;
    let context=capture.context(&binding.source_ref)?;
    let operation=super::super::super::transfer_host_runtime::operation_digest(&("personal-appearance-receive.v1",&binding,
        &capture.scope.native.personal_workspace_id,&capture.scope.native.device_id)).map_err(core_error)?;
    let scope=&capture.scope.native.personal_workspace_id;
    let (staging,object)=AppearanceCache::personal_receiver_object(&binding,&operation,scope,&capture.scope.native.device_id,scope).map_err(core_error)?;
    let receiver=TransferReceiverIntent {preparation_id:staging,device_id:capture.scope.native.device_id.clone(),storage_owner:scope.clone(),destination:object};
    let enqueue=TransferEnqueueRequest {operation_id:operation.clone(),resource:TransferResourceRequest::PersonalAppearanceDownload {
        source_ref:binding.source_ref.clone(),content_version:binding.content_version.clone(),asset_id:asset_id.into(),receiver},chunk_bytes:65_536};
    let expected=PersonalAppearanceTransferExpectation::from_enqueue(context.clone(),binding.clone(),&enqueue)?;
    let cache=Arc::new(crate::server_pixel_room_appearance::cache_for_profile(&capture.scope.profile)?);
    cache.install_personal_manifest(&capture.host,manifest,false)?;
    let mut intake=cache.personal_receiver_intake(scope,&context.source_id,&operation).map_err(core_error)?;
    let state=app.state::<super::super::super::transfer_host_runtime::DesktopTransferHostState>();
    let key=super::super::super::transfer_host_runtime::operation_digest(&(scope,&expected.descriptor.identity)).map_err(core_error)?;
    let counter=state.personal_receiver_counter(&key,&context).map_err(core_error)?;
    {
        current()?;let identity=app.state::<DesktopIdentityState>();
        let _native=identity.enter_interconnect_commit(&capture.scope)?;
        commit_current()?;
        let mut idle=counter.try_idle().map_err(core_error)?.ok_or("transfer.conflict")?;
        if let Some(original)=&intake {
            if original.retired.is_some(){return Err("transfer.expired");}
            if !original.commit_requested&&original.acceptance.is_none()&&original.disconnected.is_some_and(|since|
                since.checked_add(yichen_transfer::core::DISCONNECTION_RETENTION_MS).is_some_and(|expiry|ipc::unix_time_ms().is_ok_and(|now|now>=expiry))){
                cache.retire_disconnected_personal_receiver(original,ipc::unix_time_ms()?).map_err(core_error)?;
                idle.retire();return Err("transfer.expired");
            }
        }
        idle.bind_context(&context).map_err(core_error)?;
    }
    let _range=counter.register().map_err(core_error)?;
    let runtime=app.state::<DesktopInterconnectState>();
    let _work=runtime.register_owned_source_work()?;
    let initial=if intake.is_some(){Action::Query {identity:expected.descriptor.identity.clone()}}else{Action::Enqueue {request:enqueue}};
    let mut response=action(capture,&initial,&expected,exchange,current)?;
    let mut source_receipt=None;
    let mut attempts=0;
    let acceptance=loop {
        attempts+=1;if attempts>3{return Err("remote.response_binding_invalid");}
        match response {
            Response::Task {task,acceptance:Some(accepted),receipt}=>{
                if !matches!(task.state,UnifiedTransferState::Committing|UnifiedTransferState::EffectUncertain|UnifiedTransferState::Completed){return Err("remote.response_binding_invalid");}
                let original=intake.as_ref().ok_or("transfer.effect_uncertain")?;
                if accepted.claims.context!=original.context||accepted.claims.descriptor!=original.descriptor
                    ||accepted.claims.receiver!=original.receiver(){return Err("remote.response_binding_invalid");}
                if task.state==UnifiedTransferState::Completed {source_receipt=Some(receipt.ok_or("transfer.effect_uncertain")?);}
                break accepted;
            }
            Response::Task {task,acceptance:None,..}=>{
                let recovery=upload_recovery_action(&task)?;
                if let Some(original)=&intake{intake=Some(cache.rebind_personal_receiver_after_query(original,&context).map_err(core_error)?);}
                response=action(capture,&recovery,&expected,exchange,current)?;
            }
            Response::Enqueued {binding:task_binding,ticket,..}|Response::Ticket {binding:task_binding,ticket}=>{
                let original=cache.prepare_personal_receiver(&binding,&task_binding.descriptor,&task_binding.context,scope,
                    &capture.scope.native.device_id,scope,ipc::unix_time_ms()?).map_err(core_error)?;
                if original.context!=context{return Err("transfer.effect_uncertain");}
                let accepted=receive_bytes(app,capture,&cache,&original,&task_binding,&ticket,&expected,exchange,current,commit_current)?;
                intake=Some(original);break accepted;
            }
            _=>return Err("remote.response_binding_invalid"),
        }
    };
    accepted.set(true);
    let intake=intake.ok_or("transfer.effect_uncertain")?;
    current()?;cache.record_personal_receiver_acceptance(&intake,&acceptance).map_err(core_error)?;
    let guard=Arc::new(NativeReceiverGuard {app:app.clone(),scope:capture.scope.clone(),descriptor:intake.descriptor.clone(),
        context:intake.context.clone(),current,commit_current});
    guard.authorize(&intake.context,&intake.descriptor,AuthorizationPoint::RecoverReceipt).map_err(core_error)?;
    let receipt=match cache.lookup_transfer_asset_receipt(&intake.descriptor,&intake.context,&intake.storage_owner).map_err(core_error)?{
        Some(receipt)=>receipt,
        None=>{
            let mut sink=cache.personal_receiver_sink(&intake,guard.clone(),guard.clone()).map_err(core_error)?;
            sink.commit(CommitRequest {descriptor:&intake.descriptor,staging_id:&intake.staging_id,sha256:&binding.asset.sha256},&intake.context,guard.as_ref())
                .map_err(core_error)?
        }
    };
    if let Some(received)=source_receipt {if received!=receipt{return Err("transfer.integrity");}}
    else {
        current()?;let identity=app.state::<DesktopIdentityState>();
        let proof=identity.with_current_interconnect_material(&capture.scope,|_,device,_|
            yichen_interconnect::sign_transfer_receiver_receipt(device,TransferReceiverReceiptClaims {protocol_version:1,
                acceptance,receipt:receipt.clone()}).map_err(map_binary_error))?;
        let response=action(capture,&Action::ReceiverReceipt {proof},&expected,exchange,current)?;
        if !matches!(response,Response::Task {task,receipt:Some(received),..} if task.state==UnifiedTransferState::Completed&&received==receipt){return Err("transfer.effect_uncertain");}
    }
    current()?;cache.personal_verified_blob(&binding)?;Ok(binding)
}

fn receive_bytes(app:&AppHandle,capture:&NativePersonalAppearanceClientCapture,cache:&Arc<AppearanceCache>,intake:&PersonalAppearanceReceiverIntake,
    task_binding:&yichen_contracts::TransferTaskBinding,ticket:&yichen_contracts::TransferTaskTicket,expected:&PersonalAppearanceTransferExpectation,
    exchange:&mut Exchange<'_>,current:&(dyn Fn()->Result<(),&'static str>+Send+Sync),
    commit_current:&(dyn Fn()->Result<(),&'static str>+Send+Sync))->Result<TransferReceiverCommitAcceptance,&'static str>{
    let guard=Arc::new(NativeReceiverGuard {app:app.clone(),scope:capture.scope.clone(),descriptor:intake.descriptor.clone(),
        context:intake.context.clone(),current,commit_current});
    let mut sink=cache.personal_receiver_sink(intake,guard.clone(),guard.clone()).map_err(core_error)?;
    let source=BinaryDescriptorSource(intake.descriptor.clone());
    let checkpoint=cache.personal_receiver_checkpoint(intake,task_binding.expires_at_unix_ms).map_err(core_error)?;
    let mut session=TransferSession::restore(checkpoint,intake.descriptor.clone(),intake.context.clone(),ipc::unix_time_ms()?,CoreLimits::default(),
        guard.as_ref(),&source,&mut sink).map_err(core_error)?;
    let io=tokio::runtime::Builder::new_multi_thread().worker_threads(1).max_blocking_threads(2).enable_all().build().map_err(|_|"transfer.storage_unavailable")?;
    let mut binary=io.block_on(BinaryDataClient::connect(capture.endpoint,&capture.pinned,BinaryDataLimits::default())).map_err(map_binary_error)?;
    let state=app.state::<super::super::super::transfer_host_runtime::DesktopTransferHostState>();let scheduler=state.scheduler();
    let runtime=app.state::<DesktopInterconnectState>();
    let scheduled=ScheduledTransfer {transfer_id:super::super::super::transfer_host_runtime::operation_digest(&intake.descriptor.identity).map_err(core_error)?,
        source_id:intake.context.source_id.clone(),principal_id:capture.scope.native.owner_person_id.clone(),class:TrafficClass::Bulk,quantum_bytes:intake.descriptor.chunk_bytes};
    let result=(||{
        while let Some(offset)=session.next_missing_offset(){
            current()?;let length=intake.descriptor.chunk_length(offset).map_err(|_|"transfer.invalid_request")?;
            let _quantum=scheduler.acquire(scheduled.clone(),Instant::now()+Duration::from_secs(15),&runtime.keepalive_stopped).map_err(core_error)?;
            let chunk=match io.block_on(binary.download(ticket.bearer.expose(),&BinaryRangeRequest {transfer_id:intake.descriptor.identity.transfer_id.clone(),
                object:intake.descriptor.source.clone(),direction:TransferDirection::Download,offset,length})){
                Ok(chunk)=>chunk,
                Err(error)=>{
                    if !runtime.keepalive_stopped.load(Ordering::Acquire)&&matches!(error,yichen_interconnect::binary_data::BinaryDataError::TransportInterrupted){
                        cache.observe_personal_receiver_loss(intake,ipc::unix_time_ms()?).map_err(core_error)?;
                    }
                    return Err(map_binary_error(error));
                }
            };
            session.receive_chunk(&intake.descriptor.source.version,offset,&chunk.bytes,&chunk.sha256,ipc::unix_time_ms()?,guard.as_ref(),&mut sink).map_err(core_error)?;
            cache.record_personal_receiver_chunk(intake,&VerifiedTransferChunk {offset,length,sha256:chunk.sha256},ipc::unix_time_ms()?).map_err(core_error)?;
        }
        let sha256=session.verify_received(ipc::unix_time_ms()?,guard.as_ref(),&source,&mut sink).map_err(core_error)?;
        current()?;let identity=app.state::<DesktopIdentityState>();
        let proof=identity.with_current_interconnect_material(&capture.scope,|_,device,_|yichen_interconnect::sign_transfer_received_stream(device,
            TransferReceivedStreamClaims {protocol_version:1,descriptor:intake.descriptor.clone(),context:intake.context.clone(),
                ticket_id:ticket.ticket_id.clone(),receiver:intake.receiver(),sha256}).map_err(map_binary_error))?;
        current()?;cache.mark_personal_receiver_commit_requested(intake,ipc::unix_time_ms()?).map_err(core_error)?;
        match action(capture,&Action::PrepareReceiverCommit {proof},expected,exchange,current)?{
            Response::ReceiverCommitAccepted {acceptance,..}=>Ok(acceptance),_=>Err("transfer.effect_uncertain")
        }
    })();
    // Normal close is a drain, not a workspace-disconnection observation.
    let close=io.block_on(binary.close_until((Instant::now()+Duration::from_secs(5)).into())).map_err(map_binary_error);
    match result {Ok(acceptance)=>{let _=close;Ok(acceptance)},Err(error)=>Err(error)}
}
fn core_error(error:CoreError)->&'static str {super::super::super::transfer_host_runtime::control_error(error)}

pub(super) fn server_preflight(value:&Value,source:&PdiSoftwareSourceRefV1,session:&RemoteAuthenticatedSession,device:&str)
    ->Result<(PdiHostSourceRefV1,AuthenticatedTransferContext),&'static str>{
    let invalid="remote.response_binding_invalid";
    if value.as_object().is_none_or(|fields|fields.len()!=7)||session.kind!=yichen_contracts::RemoteAuthenticatedSessionKind::ServerMember
        ||session.device_id!=device||!session.granted_capabilities.iter().any(|capability|capability=="pixel_room.asset.read"){return Err(invalid);}
    check_source_echo(value,source)?;
    let host:PdiHostSourceRefV1=serde_json::from_value(value["host_source_ref"].clone()).map_err(|_|invalid)?;host.validate().map_err(|_|invalid)?;
    if host.person_id!=source.person_id{return Err(invalid);}
    let context:AuthenticatedTransferContext=serde_json::from_value(value["original_server_transfer_context"].clone()).map_err(|_|invalid)?;
    context.validate().map_err(|_|invalid)?;
    if context.source_id!=session.workspace_id||context.session_binding!=session.session_id||!matches!(&context.actor,
        TransferActor::ServerMember {member_id,device_id} if Some(member_id)==session.member_id.as_ref()&&device_id==device){return Err(invalid);}
    let mut descriptor=value.clone();let fields=descriptor.as_object_mut().ok_or(invalid)?;fields.remove("host_source_ref");fields.remove("original_server_transfer_context");
    manifest_descriptor(&descriptor,source)?;Ok((host,context))
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn personal_server_preflight_binds_original_member_session_epoch_and_full_host_source(){
        let session=RemoteAuthenticatedSession {schema_version:yichen_contracts::REMOTE_AUTH_SESSION_SCHEMA_VERSION,
            session_id:"1".repeat(32),kind:yichen_contracts::RemoteAuthenticatedSessionKind::ServerMember,
            server_id:Some("2".repeat(32)),workspace_id:"3".repeat(32),person_id:"4".repeat(64),device_id:"5".repeat(32),member_id:Some("6".repeat(32)),
            granted_capabilities:vec!["pixel_room.asset.read".into()],policy_generation:77,created_at_unix_ms:1,idle_expires_at_unix_ms:1000,expires_at_unix_ms:1000};
        let source=PdiSoftwareSourceRefV1 {person_id:"a".repeat(64),device_id:"b".repeat(32),source_workspace_id:"exact-original-source".into(),software_id:"beichen".into()};
        let host=PdiHostSourceRefV1 {person_id:source.person_id.clone(),device_id:"c".repeat(32),source_workspace_id:"d".repeat(32)};
        let asset=PersonalAppearanceTransferAsset {asset_id:"e".repeat(32),sha256:"f".repeat(64),byte_length:1,mime_type:"image/png".into()};
        let character=json!({"id":"original-source","ownerId":source.person_id,"name":"Original source",
            "image":{"kind":"asset","assetRef":asset.asset_id,"width":1,"height":1}});
        let version=yichen_server::compute_personal_pixel_ai_appearance_version(&character,std::slice::from_ref(&asset)).unwrap();
        let manifest=PersonalAppearanceManifest {source_ref:source.clone(),content_version:version,character,assets:vec![asset]};
        let context=AuthenticatedTransferContext {source_id:session.workspace_id.clone(),actor:TransferActor::ServerMember {
            member_id:session.member_id.clone().unwrap(),device_id:session.device_id.clone()},session_binding:session.session_id.clone(),connection_epoch:9182};
        let mut value=manifest.describe(0).unwrap();value["host_source_ref"]=serde_json::to_value(&host).unwrap();value["original_server_transfer_context"]=serde_json::to_value(&context).unwrap();
        assert_eq!(server_preflight(&value,&source,&session,&session.device_id).unwrap(),(host,context));
        for (field,replacement) in [("session_binding",json!("7".repeat(32))),("source_id",json!("another-workspace")),("connection_epoch",json!(0))]{
            let mut wrong=value.clone();wrong["original_server_transfer_context"][field]=replacement;
            assert!(server_preflight(&wrong,&source,&session,&session.device_id).is_err(),"{field}");
        }
        let mut wrong=value.clone();wrong["host_source_ref"]["person_id"]="1".repeat(64).into();assert!(server_preflight(&wrong,&source,&session,&session.device_id).is_err());
        let mut wrong=value.clone();wrong["source_ref"]["source_workspace_id"]="different-source".into();assert!(server_preflight(&wrong,&source,&session,&session.device_id).is_err());
        let mut other=session.clone();other.device_id="7".repeat(32);assert!(server_preflight(&value,&source,&other,&other.device_id).is_err());
        other=session;other.granted_capabilities.clear();assert!(server_preflight(&value,&source,&other,&other.device_id).is_err());
    }
    #[test]
    fn personal_manifest_consumer_rejects_wrong_source_version_offsets_cached_and_hash(){
        let source=PdiSoftwareSourceRefV1 {person_id:"a".repeat(64),device_id:"b".repeat(32),source_workspace_id:"original-source".into(),software_id:"beichen".into()};
        let asset=PersonalAppearanceTransferAsset {asset_id:"c".repeat(32),sha256:"d".repeat(64),byte_length:1,mime_type:"image/png".into()};
        let character=json!({"id":"native-source","ownerId":source.person_id,"name":"Source","image":{"kind":"asset","assetRef":asset.asset_id,"width":2,"height":2}});
        let version=yichen_server::compute_personal_pixel_ai_appearance_version(&character,std::slice::from_ref(&asset)).unwrap();
        let manifest=PersonalAppearanceManifest {source_ref:source.clone(),content_version:version.clone(),character,assets:vec![asset]};
        let encoded=manifest.content_encoded().unwrap();let total=encoded.len();
        let descriptor=json!({"source_ref":source,"content_version":version,"selection_revision":version,"total_byte_length":total,"unique_uploaded_asset_bytes":0});
        assert_eq!(manifest_descriptor(&descriptor,&source).unwrap(),(version.clone(),total));
        let mut too_large=descriptor.clone();too_large["total_byte_length"]=(crate::pixel_ai_appearance_cache::MANIFEST_MAX_BYTES+1).into();
        assert!(manifest_descriptor(&too_large,&source).is_err());
        let reply=json!({"source_ref":source,"content_version":version,"selection_revision":version,"total_byte_length":total,
            "byte_offset":0,"next_byte_offset":total,"eof":true,"cached":false,"fragment":encoded});
        let mut accepted=String::new();append_manifest_fragment(&mut accepted,&reply,&source,&version,total).unwrap();
        assert_eq!(decode_manifest_content(&source,&version,&accepted).unwrap(),manifest);
        for (field,value) in [("cached",json!(true)),("eof",json!(false)),("byte_offset",json!(1)),("next_byte_offset",json!(total+1)),
            ("content_version",json!("e".repeat(64))),("selection_revision",json!("e".repeat(64))),("total_byte_length",json!(total+1))]{
            let mut wrong=reply.clone();wrong[field]=value;
            assert!(append_manifest_fragment(&mut String::new(),&wrong,&source,&version,total).is_err(),"{field}");
        }
        let mut wrong=reply;wrong["source_ref"]["source_workspace_id"]="another-source".into();
        assert!(append_manifest_fragment(&mut String::new(),&wrong,&source,&version,total).is_err());
        assert!(decode_manifest_content(&source,&"e".repeat(64),&accepted).is_err());
        let mut wrong_owner=source;wrong_owner.person_id="e".repeat(64);assert!(decode_manifest_content(&wrong_owner,&version,&accepted).is_err());
    }
}
