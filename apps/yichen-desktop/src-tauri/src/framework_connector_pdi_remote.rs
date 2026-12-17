use super::*;
use crate::interconnect_runtime::{DesktopInterconnectState, pdi_client};
use crate::workspace_connections::{KnownWorkspaceConnection, WorkspaceConnectionStore};
use std::sync::atomic::{AtomicBool, Ordering};
use yichen_contracts::WorkspaceEntryKind;
use yichen_server::{PersonalConversationEvents, PersonalConversationIssuedEventSource};
use yichen_contracts::{PdiIssuedEventSourceV3,PdiRelayEventsV3,PdiRelayAckV3,PdiRelayAcknowledgedV3,
    PdiRelayAiPublishV3,PdiRelayAiReceiptV3,PdiDeliveryRefV1,PdiRelayScopesV1,
    PdiRelayScopeStatusSnapshotV1,PdiRelayScopeStateV1};

#[derive(Default)]
pub(crate) struct RemotePersonalPump {
    epoch: Option<String>,
    rejections: IngressCooldown,
    stopped_sources: BTreeMap<String, String>,
    reproof_cursors:BTreeMap<String,(String,bool,Option<String>,WorkbenchFeedbackReproofCursor)>,
    receive_edges:BTreeMap<String,(String,bool,bool)>,
    restore_checked:BTreeMap<String,String>,
    scope_status_unsupported:BTreeMap<String,String>,
}

struct ReceiveEdge { enabled:bool, reenabled:bool, resume_required:bool }

impl RemotePersonalPump {
    fn observe_receive(&mut self,workspace:&str,namespace:&str,receive:bool)->ReceiveEdge {
        let previous=self.receive_edges.get(workspace).filter(|(source,_,_)|source==namespace).cloned();
        let enabled=receive && !previous.as_ref().is_some_and(|(_,enabled,_)|*enabled);
        let reenabled=receive && previous.as_ref().is_some_and(|(_,enabled,_)|!*enabled);
        let required=previous.as_ref().is_some_and(|(_,_,required)|*required);
        self.receive_edges.insert(workspace.to_owned(),(namespace.to_owned(),receive,required));
        ReceiveEdge {enabled,reenabled,resume_required:reenabled && required}
    }

    fn note_host_failure(&mut self,workspace:&str,code:&str) {
        if code=="workspace.legacy_settlement_required" && let Some(edge)=self.receive_edges.get_mut(workspace) {edge.2=true;}
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RelayDelivery {response_id:String,lease_token:String,route:Value,publication:PdiRelayAiPublishV3,
    #[serde(default)] media_sources:Vec<crate::interconnect_runtime::conversation_media_native::LocalConversationMediaSource>}

fn relay_payload(target:&pdi_client::VerifiedPdiTarget,issued:&PdiIssuedEventSourceV3)->Result<Value,&'static str> {
    issued.validate().map_err(|_|"beichen.framework_response_invalid")?;
    if issued.delivery.target_source_ref!=target.receiver_source_ref() {return Err("beichen.framework_ingress_rejected");}
    let event=serde_json::to_value(&issued.event).map_err(|_|"beichen.framework_response_invalid")?;
    Ok(json!({"route_version":RELAY_ROUTE_VERSION,"workspace_id":event["origin"]["workspace_id"],
        "host_source_ref":target.host_source_ref(),"account_id":event["actor"]["account_id"],"account_name":event["actor"]["display_name"],
        "actor_kind":event["actor"]["kind"],"conversation_id":event["conversation"]["id"],"conversation_kind":event["conversation"]["kind"],
        "event_id":event["event_id"],"text":event["text"],"timestamp_ms":event["timestamp_ms"],"origin":event["origin"],"delivery":issued.delivery}))
}

fn invoke_relay(app:&AppHandle,scope:&AuthenticatedInterconnectScope,target:&pdi_client::VerifiedPdiTarget,
    operation:&str,payload:Value,mutation:bool)->Result<Value,(&'static str,bool)> {
    pdi_client::invoke_remote(app,scope,target,operation,payload,
        if mutation {RemoteRequestEffect::Mutation} else {RemoteRequestEffect::ReadOnly})
}

fn relay_source(app:&AppHandle,scope:&AuthenticatedInterconnectScope,target:&pdi_client::VerifiedPdiTarget,
    delivery:&PdiDeliveryRefV1)->Result<PdiIssuedEventSourceV3,(&'static str,bool)> {
    let issued:PdiIssuedEventSourceV3=serde_json::from_value(invoke_relay(app,scope,target,"pdi.event_source",json!({"delivery":delivery}),false)?)
        .map_err(|_|("beichen.framework_response_invalid",false))?;
    issued.validate().map_err(|_|("beichen.framework_response_invalid",false))?;
    if issued.delivery!=*delivery || issued.delivery.target_source_ref!=target.receiver_source_ref() {
        return Err(("beichen.framework_ack_scope_invalid",false));
    }
    Ok(issued)
}

pub(super) fn reprove_message(app:&AppHandle,scope:&AuthenticatedInterconnectScope,target:&pdi_client::VerifiedPdiTarget,
    route:&Value)->Result<Value,&'static str> {
    let message=if route["route_version"]==RELAY_ROUTE_VERSION {
        let delivery:PdiDeliveryRefV1=serde_json::from_value(route["delivery"].clone()).map_err(|_|"beichen.framework_ack_scope_invalid")?;
        relay_payload(target,&relay_source(app,scope,target,&delivery).map_err(|(code,_)|code)?)?
    } else {
        let event=route["event_id"].as_str().ok_or("beichen.framework_ack_scope_invalid")?;
        payload(target,&source(app,scope,target,event).map_err(|(code,_)|code)?)
    };
    if route_for(&message)?!=*route {return Err("beichen.framework_ack_scope_invalid");}
    Ok(message)
}

fn recover_relay_ack(app:&AppHandle,beichen:&DesktopBeichenState,scope:&AuthenticatedInterconnectScope,
    target:&pdi_client::VerifiedPdiTarget)->Result<(),&'static str> {
    let page=admission_page(app,beichen,scope,Some(target),RELAY_ROUTE_VERSION,"framework.pdi.acks.pending",None)?;
    let mut groups:Vec<Vec<PdiDeliveryRefV1>>=Vec::new();
    for record in &page.records {
        let delivery:PdiDeliveryRefV1=serde_json::from_value(record.route["delivery"].clone()).map_err(|_|"beichen.framework_ack_scope_invalid")?;
        if let Some(group)=groups.iter_mut().find(|group|group[0].scope==delivery.scope){group.push(delivery);}
        else{groups.push(vec![delivery]);}
    }
    groups.sort_by_key(|group|matches!(&group[0].scope,yichen_contracts::PdiRelayScopeV1::Server {..}));
    let mut failure=None;
    for deliveries in groups {
    let result=(||{
    for delivery in &deliveries {
        let issued=relay_source(app,scope,target,&delivery).map_err(|(code,_)|code)?;
        let record=page.records.iter().find(|record|record.route["delivery"]==json!(delivery)).ok_or("beichen.framework_ack_scope_invalid")?;
        if route_for(&relay_payload(target,&issued)?)?!=record.route{return Err("beichen.framework_ack_scope_invalid");}
    }
    let ack:PdiRelayAcknowledgedV3=serde_json::from_value(invoke_relay(app,scope,target,"pdi.ack",
        serde_json::to_value(PdiRelayAckV3 {deliveries:deliveries.clone()}).map_err(|_|"beichen.framework_response_invalid")?,true)
        .map_err(|(code,_)|code)?).map_err(|_|"beichen.framework_response_invalid")?;
    let mut confirmations=Vec::new();let mut seen=Vec::new();
    for delivery in ack.acknowledged_deliveries {
        if !deliveries.contains(&delivery) || seen.contains(&delivery) {return Err("beichen.framework_ack_subset_invalid");}
        let record=page.records.iter().find(|record|record.route["delivery"]==json!(delivery)).ok_or("beichen.framework_ack_subset_invalid")?;
        confirmations.push(json!({"run_id":record.run_id,"key":record.key}));seen.push(delivery);
    }
    persist_confirmations(app,beichen,scope,Some(target),RELAY_ROUTE_VERSION,confirmations)
    })();
    if let Err(code)=result {failure.get_or_insert(code);}
    }
    failure.map_or(Ok(()),Err)
}

fn observe_scope_status(app:&AppHandle,scope:&AuthenticatedInterconnectScope,target:&pdi_client::VerifiedPdiTarget,
    unsupported:&mut BTreeMap<String,String>){
    if unsupported.get(target.workspace_id()).map(String::as_str)==Some(target.stable_namespace()){return;}
    let result=(||{
        let snapshot:PdiRelayScopeStatusSnapshotV1=serde_json::from_value(invoke_relay(app,scope,target,"pdi.scope_status",json!({}),false)
            .map_err(|(code,_)|code)?).map_err(|_|"beichen.framework_response_invalid")?;
        snapshot.validate_source_binding(&target.host_source_ref(),&target.receiver_source_ref()).map_err(|_|"beichen.framework_response_invalid")?;
        if snapshot.server.state==PdiRelayScopeStateV1::Unavailable {
            // Bounded wire codes are translated to native static diagnostics.
            let code=match snapshot.server.code.as_deref(){
                Some("workspace.source_mismatch")=>"workspace.source_mismatch",
                Some("workspace.access_denied")=>"workspace.access_denied",
                Some("workspace.legacy_settlement_required")=>"workspace.legacy_settlement_required",
                _=>"workspace.business_unavailable",
            };
            crate::interconnect_debug::record("framework.pdi_server_scope",Some(code),0,None,None);
        }
        Ok::<_,&'static str>(())
    })();
    if let Err(code)=result {
        if code=="remote.unsupported_operation" {unsupported.insert(target.workspace_id().to_owned(),target.stable_namespace().to_owned());}
        crate::interconnect_debug::record("framework.pdi_scope_status",Some(code),0,None,None);
    }
}

fn reprove_accepted(app:&AppHandle,beichen:&DesktopBeichenState,scope:&AuthenticatedInterconnectScope,
    target:&pdi_client::VerifiedPdiTarget,relay:bool,cursor:&mut Option<String>)->Result<(),&'static str> {
    let version=if relay {RELAY_ROUTE_VERSION} else {ROUTE_VERSION};
    let page=admission_page(app,beichen,scope,Some(target),version,"framework.pdi.accepted.read",cursor.as_deref())?;
    for record in &page.records {
        let message=if relay {
            let delivery:PdiDeliveryRefV1=serde_json::from_value(record.route["delivery"].clone()).map_err(|_|"beichen.framework_ack_scope_invalid")?;
            relay_payload(target,&relay_source(app,scope,target,&delivery).map_err(|(code,_)|code)?)?
        } else {payload(target,&source(app,scope,target,&record.key.event_id).map_err(|(code,_)|code)?)};
        if route_for(&message)?!=record.route {return Err("beichen.framework_ack_scope_invalid");}
        let result=native_operation(app,beichen,scope,Some(target),Some(message),"framework.pdi.run.rebind",json!({"run_id":record.run_id}))?;
        if result.get("rebound")!=Some(&json!(true)) || result.get("run_id")!=Some(&json!(record.run_id)) {return Err("beichen.framework_response_invalid");}
    }
    *cursor=page.next_cursor;
    Ok(())
}

fn matching_relay_receipt(receipt:&PdiRelayAiReceiptV3,delivery:&RelayDelivery,target:&pdi_client::VerifiedPdiTarget)->bool {
    match receipt {
        PdiRelayAiReceiptV3::Published {publication_id,source_workspace_id,source_device_id,event_id,conversation_id,output_sha256,delivery:issued,..} =>
            publication_id==&delivery.publication.publication_id && source_workspace_id==target.workspace_id() && source_device_id==target.owner_device_id()
            && event_id==&delivery.publication.event_id && conversation_id==&delivery.publication.conversation_id
            && output_sha256==&delivery.publication.output_sha256 && issued==&delivery.publication.delivery,
        PdiRelayAiReceiptV3::NotFound {..}=>false,
    }
}

fn relay_publication(app:&AppHandle,scope:&AuthenticatedInterconnectScope,target:&pdi_client::VerifiedPdiTarget,
    delivery:&RelayDelivery)->Result<PdiRelayAiReceiptV3,(&'static str,bool)> {
    let invalid=("workspace.idempotency_conflict",false);
    let issued=&delivery.publication.delivery;
    let expected="pdi-desktop-".to_owned()+&digest(&json!([RELAY_ROUTE_VERSION,target.host_source_ref(),issued.scope,
        issued.recipient_actor_ref,issued.target_source_ref,issued.event_id,delivery.response_id])).map_err(|code|(code,false))?;
    if delivery.route["host_source_ref"]!=json!(target.host_source_ref()) || delivery.route["delivery"]!=json!(issued)
        || expected!=delivery.publication.publication_id || digest(&delivery.publication.output).map_err(|code|(code,false))?!=delivery.publication.output_sha256 {
        return Err(invalid);
    }
    let receipt:PdiRelayAiReceiptV3=serde_json::from_value(invoke_relay(app,scope,target,"pdi.ai_receipt",
        json!({"publication_id":delivery.publication.publication_id,"delivery":issued}),false)?).map_err(|_|invalid)?;
    let receipt=if matches!(&receipt,PdiRelayAiReceiptV3::NotFound {..}) {
        let original=relay_source(app,scope,target,issued)?;
        if route_for(&relay_payload(target,&original).map_err(|code|(code,false))?).map_err(|code|(code,false))?!=delivery.route {return Err(invalid);}
        let operation=if delivery.publication.output.get("version").and_then(Value::as_u64)==Some(1) {
            let output:yichen_contracts::PdiConversationContentOutputV1=serde_json::from_value(delivery.publication.output.clone()).map_err(|_|invalid)?;
            output.validate().map_err(|_|invalid)?;
            pdi_client::upload_remote_conversation_content(app,scope,target,issued.scope.clone(),&delivery.publication.conversation_id,
                yichen_contracts::ConversationMediaPublicationV1::AiReply {publication_id:delivery.publication.publication_id.clone(),delivery:issued.clone()},
                &output.content,&delivery.media_sources)?;
            "pdi.content_ai_publish_v1"
        } else {
            if !delivery.media_sources.is_empty(){return Err(invalid);}
            "pdi.ai_publish"
        };
        serde_json::from_value(invoke_relay(app,scope,target,operation,serde_json::to_value(&delivery.publication).map_err(|_|invalid)?,true)?)
            .map_err(|_|("beichen.framework_response_invalid",true))?
    } else {receipt};
    if !matching_relay_receipt(&receipt,delivery,target) {return Err(invalid);}
    if delivery.publication.output.get("version").and_then(Value::as_u64)==Some(1) {
        let output:yichen_contracts::PdiConversationContentOutputV1=serde_json::from_value(delivery.publication.output.clone()).map_err(|_|invalid)?;
        output.validate().map_err(|_|invalid)?;
        let key=crate::interconnect_runtime::conversation_media_native::ai_content_source_key(target.workspace_id(),&delivery.publication.conversation_id,
            &yichen_contracts::ConversationMediaPublicationV1::AiReply {publication_id:delivery.publication.publication_id.clone(),delivery:issued.clone()}).map_err(|code|(code,false))?;
        crate::interconnect_runtime::conversation_media_native::complete_ai_content_publication(app,scope,&output.content,&key,ipc::unix_time_ms().map_err(|code|(code,false))?);
    }
    Ok(receipt)
}

fn drain_relay(app:&AppHandle,identity:&DesktopIdentityState,beichen:&DesktopBeichenState,scope:&AuthenticatedInterconnectScope,
    target:&pdi_client::VerifiedPdiTarget)->Result<(),&'static str> {
    let deliveries:Vec<RelayDelivery>=serde_json::from_value(native_operation(app,beichen,scope,Some(target),None,
        "framework.pdi.responses.claim",json!({"route_version":RELAY_ROUTE_VERSION,"limit":4}))?["deliveries"].clone())
        .map_err(|_|"beichen.framework_response_invalid")?;
    for delivery in deliveries {
        identity.check_interconnect_scope(scope)?;
        let (status,receipt)=match relay_publication(app,scope,target,&delivery) {
            Ok(receipt)=>("delivered",Some(receipt)),
            Err(("workspace.invalid_request"|"workspace.idempotency_conflict"|"conversation.media_unsupported",false))=>("failed",None),
            Err(_)=>("publication_uncertain",None),
        };
        identity.check_interconnect_scope(scope)?;
        native_operation(app,beichen,scope,Some(target),None,"framework.pdi.responses.settle",json!({"route_version":RELAY_ROUTE_VERSION,
            "response_id":delivery.response_id,"lease_token":delivery.lease_token,"status":status,"receipt":receipt}))?;
    }
    Ok(())
}

fn ingress_relay(app:&AppHandle,beichen:&DesktopBeichenState,scope:&AuthenticatedInterconnectScope,
    target:&pdi_client::VerifiedPdiTarget,receive:bool,unsupported:&mut BTreeMap<String,String>,
    rejections:&mut IngressCooldown)->Result<(),&'static str> {
    let known=|(code,_)|code;
    if !receive {
        let stopped=invoke_relay(app,scope,target,"pdi.stop_accepting",json!({"accepting":false}),true).map(|_|()).map_err(known);
        observe_scope_status(app,scope,target,unsupported);
        let acknowledged=recover_relay_ack(app,beichen,scope,target);
        return stopped.and(acknowledged);
    }
    let pending_ack=recover_relay_ack(app,beichen,scope,target);
    let profile:FrameworkPublicProfile=serde_json::from_value(sidecar(beichen,&scope.native.owner_person_id,"framework.profile.read",json!({}))?)
        .map_err(|_|"beichen.framework_profile_invalid")?;
    invoke_relay(app,scope,target,"pdi.profile_publish",json!({"revision":format!("desktop-{}",digest(&json!([
        profile.revision,profile.display_name,profile.avatar_data_url]))?),"display_name":profile.display_name,"avatar_data_url":profile.avatar_data_url}),true).map_err(known)?;
    invoke_relay(app,scope,target,"pdi.start_accepting",json!({"accepting":true}),true).map_err(known)?;
    observe_scope_status(app,scope,target,unsupported);
    let scopes:PdiRelayScopesV1=serde_json::from_value(invoke_relay(app,scope,target,"pdi.relay_scopes",json!({}),false).map_err(known)?)
        .map_err(|_|"beichen.framework_response_invalid")?;
    scopes.validate_source_binding(&target.host_source_ref(),&target.receiver_source_ref()).map_err(|_|"beichen.framework_response_invalid")?;
    for relay_scope in scopes.scopes {
        // Consent is re-read at each scope; the original admission lock below
        // closes the final OFF/admission race without treating discovery as authority.
        if sidecar(beichen,&scope.native.owner_person_id,"framework.settings.read",json!({}))?["join_connected_servers"]!=true {break;}
        let batch:PdiRelayEventsV3=serde_json::from_value(invoke_relay(app,scope,target,"pdi.pull",json!({"scope":relay_scope,"cursor":null,"limit":8}),false).map_err(known)?)
            .map_err(|_|"beichen.framework_response_invalid")?;
        rejections.personal_batch(target.stable_namespace(), &batch.events,
            |item| (&item.event.conversation.id, &item.event.event_id), |pulled| {
            let issued=relay_source(app,scope,target,&pulled.delivery).map_err(known)?;
            if &issued!=pulled {return Err("beichen.framework_ingress_rejected");}
            let result=native_operation(app,beichen,scope,Some(target),Some(relay_payload(target,&issued)?),"framework.pdi.message.submit",json!({}))?;
            if result.get("accepted")!=Some(&json!(true)) || result.get("accepted_event_ids")!=Some(&json!([issued.event.event_id])) {return Err("beichen.framework_ingress_rejected");}
            Ok(())
        })?;
    }
    pending_ack.and(recover_relay_ack(app,beichen,scope,target))
}

// Only the pinned native client constructs this evidence. Wire DTOs and UI
// arguments cannot enter the governance alias path directly.
struct VerifiedRemoteEvent(PersonalConversationIssuedEventSource);

fn verify_source(
    source: PersonalConversationIssuedEventSource,
    owner: &str,
    event_id: &str,
) -> Result<VerifiedRemoteEvent, &'static str> {
    let lower_hex = |value: &str, length: usize| {
        value.len() == length
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    };
    if source.person_id != owner
        || source.event.event_id != event_id
        || !lower_hex(&source.device_id, 32)
        || source.source_workspace_id.is_empty()
        || source.source_workspace_id.len() > 512
        || source
            .source_workspace_id
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err("beichen.framework_owner_binding_not_ready");
    }
    match source.event.actor.kind.as_str() {
        "user"
            if native_device_principal_id(owner, &source.device_id)?
                == source.event.actor.account_id => {}
        "bot" if lower_hex(&source.event.actor.account_id, 32) => {}
        _ => return Err("beichen.framework_owner_binding_not_ready"),
    }
    Ok(VerifiedRemoteEvent(source))
}

fn invoke(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &pdi_client::VerifiedPdiTarget,
    operation: &str,
    payload: Value,
    mutation: bool,
) -> Result<Value, (&'static str, bool)> {
    pdi_client::invoke_remote_legacy(
        app,
        scope,
        target,
        operation,
        payload,
        if mutation {
            RemoteRequestEffect::Mutation
        } else {
            RemoteRequestEffect::ReadOnly
        },
    )
}

fn source(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &pdi_client::VerifiedPdiTarget,
    event_id: &str,
) -> Result<VerifiedRemoteEvent, (&'static str, bool)> {
    let data = invoke(
        app,
        scope,
        target,
        "pdi.event_source",
        json!({"event_id":event_id}),
        false,
    )?;
    let source =
        serde_json::from_value(data).map_err(|_| ("beichen.framework_response_invalid", false))?;
    verify_source(source, &scope.native.owner_person_id, event_id).map_err(|code| (code, false))
}

fn payload(target: &pdi_client::VerifiedPdiTarget, source: &VerifiedRemoteEvent) -> Value {
    event_payload(
        target.workspace_id(),
        target.owner_device_id(),
        &source.0.source_workspace_id,
        &source.0.device_id,
        &source.0.event,
    )
}

pub(super) fn recover_ack(app:&AppHandle, beichen:&DesktopBeichenState, scope:&AuthenticatedInterconnectScope,
    target:&pdi_client::VerifiedPdiTarget) -> Result<bool, &'static str> {
    let page = pending_admissions(app,beichen,scope,Some(target))?;
    let ids:Vec<_> = page.records.iter().map(|record| record.key.event_id.clone()).collect();
    for record in &page.records {
        let issued = source(app,scope,target,&record.key.event_id).map_err(|(code,_)|code)?;
        if route_for(&payload(target,&issued))? != record.route { return Err("beichen.framework_ack_scope_invalid"); }
    }
    if !ids.is_empty() {
        let ack = invoke(app,scope,target,"pdi.ack",json!({"event_ids":ids}),true).map_err(|(code,_)|code)?;
        let acknowledged:Vec<String> = serde_json::from_value(ack.get("acknowledged_event_ids").cloned()
            .ok_or("beichen.framework_response_invalid")?).map_err(|_|"beichen.framework_response_invalid")?;
        persist_ack_subset(app,beichen,scope,Some(target),&page.records,&acknowledged)?;
    }
    Ok(page.admission_blocked)
}

fn publication(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &pdi_client::VerifiedPdiTarget,
    delivery: &Delivery,
) -> Result<PersonalConversationAiReceipt, (&'static str, bool)> {
    let invalid = || ("workspace.idempotency_conflict", false);
    if delivery.route["workspace_id"] != target.workspace_id()
        || delivery.route["host_device_id"] != target.owner_device_id()
        || publication_id(&delivery.route, &delivery.response_id).map_err(|code| (code, false))?
            != delivery.publication.publication_id
        || digest(&delivery.publication.output).map_err(|code| (code, false))?
            != delivery.publication.output_sha256
    {
        return Err(invalid());
    }
    let saved: PersonalConversationAiReceipt = serde_json::from_value(invoke(
        app,
        scope,
        target,
        "pdi.ai_receipt",
        json!({"publication_id":delivery.publication.publication_id}),
        false,
    )?)
    .map_err(|_| ("beichen.framework_response_invalid", false))?;
    let receipt = match saved {
        PersonalConversationAiReceipt::Published { .. } => saved,
        PersonalConversationAiReceipt::NotFound { .. } => {
            let source = source(app, scope, target, &delivery.publication.event_id)?;
            if route_for(&payload(target, &source)).map_err(|code| (code, false))? != delivery.route
                || delivery.publication.conversation_id != source.0.event.conversation.id
            {
                return Err(invalid());
            }
            serde_json::from_value(invoke(
                app,
                scope,
                target,
                "pdi.ai_publish",
                serde_json::to_value(&delivery.publication).map_err(|_| invalid())?,
                true,
            )?)
            .map_err(|_| ("beichen.framework_response_invalid", true))?
        }
    };
    if !matching_receipt(
        &receipt,
        &delivery.publication,
        target.workspace_id(),
        target.owner_device_id(),
    ) {
        return Err(invalid());
    }
    Ok(receipt)
}

fn drain(
    app: &AppHandle,
    identity: &DesktopIdentityState,
    beichen: &DesktopBeichenState,
    scope: &AuthenticatedInterconnectScope,
    target: &pdi_client::VerifiedPdiTarget,
) -> Result<(), &'static str> {
    identity.check_interconnect_scope(scope)?;
    let claimed = sidecar(
        beichen,
        &scope.native.owner_person_id,
        "framework.pdi.responses.claim",
        json!({"workspace_id":target.workspace_id(),"host_device_id":target.owner_device_id(),"limit":4}),
    )?;
    let deliveries: Vec<Delivery> = serde_json::from_value(
        claimed
            .get("deliveries")
            .cloned()
            .ok_or("beichen.framework_response_invalid")?,
    )
    .map_err(|_| "beichen.framework_response_invalid")?;
    for delivery in deliveries {
        identity.check_interconnect_scope(scope)?;
        let (status, receipt) = match publication(app, scope, target, &delivery) {
            Ok(receipt) => ("delivered", Some(receipt)),
            Err(("workspace.invalid_request" | "workspace.idempotency_conflict", false)) => {
                ("failed", None)
            }
            Err(_) => ("publication_uncertain", None),
        };
        identity.check_interconnect_scope(scope)?;
        sidecar(
            beichen,
            &scope.native.owner_person_id,
            "framework.pdi.responses.settle",
            json!({"workspace_id":target.workspace_id(),"host_device_id":target.owner_device_id(),
                "response_id":delivery.response_id,"lease_token":delivery.lease_token,
                "status":status,"receipt":receipt}),
        )?;
    }
    Ok(())
}

fn ingress(
    app: &AppHandle,
    identity: &DesktopIdentityState,
    beichen: &DesktopBeichenState,
    scope: &AuthenticatedInterconnectScope,
    target: &pdi_client::VerifiedPdiTarget,
    receive: bool,
    stopped_sources: &mut BTreeMap<String, String>,
    rejections: &mut IngressCooldown,
) -> Result<(), &'static str> {
    let known = |(code, _)| code;
    if !receive {
        // Reconcile persistent host consent at least once per native login,
        // including a previous process's successful or uncertain start.
        let stopped=if stopped_sources
            .get(target.workspace_id())
            .map(String::as_str)
            != Some(target.stable_namespace())
        {
            let result=invoke(
                app,
                scope,
                target,
                "pdi.stop_accepting",
                json!({"accepting":false}),
                true,
            )
            .map(|_|()).map_err(known);
            if result.is_ok() { stopped_sources.insert(
                target.workspace_id().to_owned(),
                target.stable_namespace().to_owned(),
            ); }
            result
        } else {Ok(())};
        let acknowledged=recover_ack(app,beichen,scope,target).map(|_|());
        return stopped.and(acknowledged);
    }
    if recover_ack(app,beichen,scope,target)? {
        invoke(app,scope,target,"pdi.stop_accepting",json!({"accepting":false}),true).map_err(known)?;
        return Ok(());
    }
    let profile: FrameworkPublicProfile = serde_json::from_value(sidecar(
        beichen,
        &scope.native.owner_person_id,
        "framework.profile.read",
        json!({}),
    )?)
    .map_err(|_| "beichen.framework_profile_invalid")?;
    let request = PersonalConversationProfilePublish {
        revision: format!(
            "desktop-{}",
            digest(&json!([
                profile.revision,
                profile.display_name,
                profile.avatar_data_url
            ]))?
        ),
        display_name: profile.display_name,
        avatar_data_url: profile.avatar_data_url,
    };
    invoke(
        app,
        scope,
        target,
        "pdi.profile_publish",
        serde_json::to_value(request).map_err(|_| "beichen.framework_profile_invalid")?,
        true,
    )
    .map_err(known)?;
    // An uncertain start must invalidate the remembered stop as well.
    stopped_sources.remove(target.workspace_id());
    invoke(
        app,
        scope,
        target,
        "pdi.start_accepting",
        json!({"accepting":true}),
        true,
    )
    .map_err(known)?;
    let batch: PersonalConversationEvents = serde_json::from_value(
        invoke(
            app,
            scope,
            target,
            "pdi.pull",
            json!({"cursor":null,"limit":8}),
            false,
        )
        .map_err(known)?,
    )
    .map_err(|_| "beichen.framework_response_invalid")?;
    rejections.personal_batch(target.stable_namespace(), &batch.events,
        |event| (&event.conversation.id, &event.event_id), |event| {
        let verified = source(app, scope, target, &event.event_id).map_err(known)?;
        if &verified.0.event != event {
            return Err("beichen.framework_ingress_rejected");
        }
        identity.check_interconnect_scope(scope)?;
        let accepted = native_operation(app,beichen,scope,Some(target),Some(payload(target,&verified)),
            "framework.pdi.message.submit",json!({}))?;
        if accepted.get("accepted") != Some(&json!(true))
            || accepted.get("accepted_event_ids") != Some(&json!([event.event_id]))
        {
            return Err("beichen.framework_ingress_rejected");
        }
        Ok(())
    })?;
    recover_ack(app,beichen,scope,target)?;
    Ok(())
}

pub(crate) fn remote_tick(
    app: &AppHandle,
    stopped: &AtomicBool,
    pump: &mut RemotePersonalPump,
) -> Result<(), &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let Some(scope) = identity.authenticated_interconnect_scope()? else {
        *pump = RemotePersonalPump::default();
        return Ok(());
    };
    let beichen = app.state::<DesktopBeichenState>();
    match beichen.ensure_person_ready(&scope.native.owner_person_id) {
        Ok(()) => {}
        Err("beichen.not_ready" | "beichen.identity_not_bound") => return Ok(()),
        Err(code) => return Err(code),
    }
    if pump.epoch.as_deref() != Some(&scope.epoch) {
        pump.rejections = IngressCooldown::default();
        pump.stopped_sources.clear();
        pump.reproof_cursors.clear();pump.receive_edges.clear();
        pump.restore_checked.clear();
        pump.scope_status_unsupported.clear();
        pump.epoch = Some(scope.epoch.clone());
    }
    let runtime = app.state::<DesktopInterconnectState>();
    let connected = runtime.connected_personal_workspaces(&scope)?;
    let peers: Vec<KnownWorkspaceConnection> = WorkspaceConnectionStore::load(&scope.profile)?
        .into_iter()
        .filter(|entry| {
            entry.kind == WorkspaceEntryKind::TrustedDevice
                && entry.personal_link_id.is_none()
                && entry.workspace_id != scope.native.personal_workspace_id
        })
        .collect();
    pump.stopped_sources
        .retain(|workspace, _| peers.iter().any(|peer| &peer.workspace_id == workspace));
    pump.reproof_cursors.retain(|workspace,_|peers.iter().any(|peer|&peer.workspace_id==workspace));
    pump.receive_edges.retain(|workspace,_|peers.iter().any(|peer|&peer.workspace_id==workspace));
    pump.restore_checked.retain(|workspace,_|peers.iter().any(|peer|&peer.workspace_id==workspace));
    pump.scope_status_unsupported.retain(|workspace,_|peers.iter().any(|peer|&peer.workspace_id==workspace));
    let mut failure = None;
    for peer in peers {
        if stopped.load(Ordering::Acquire) {
            break;
        }
        let result = (|| {
            let target = pdi_client::capture_verified_target(app, &scope, &peer.workspace_id)?;
            let mut relay=pdi_client::relay_source_active(app,&scope,&target)?;
            if !relay && pump.restore_checked.get(&peer.workspace_id).map(String::as_str)!=Some(target.request_fence()) {
                if let Some(evidence)=restore_remote_v3_activation(app,&beichen,&scope,&target)? {
                    pdi_client::activate_v3(app,&scope,&target,evidence)?;
                    relay=true;
                }
                pump.restore_checked.insert(peer.workspace_id.clone(),target.request_fence().to_owned());
            }
            // Accepted output remains eligible even when disconnected or the
            // receive toggle is off. The native target is still revalidated.
            let outbound = if relay {drain_relay(app,&identity,&beichen,&scope,&target)} else {drain(app, &identity, &beichen, &scope, &target)};
            let ingress = (|| {
                let settings = sidecar(
                    &beichen,
                    &scope.native.owner_person_id,
                    "framework.settings.read",
                    json!({}),
                )?;
                let receive = settings
                    .get("join_connected_servers")
                    .and_then(Value::as_bool)
                    .ok_or("beichen.framework_response_invalid")?
                    && connected.contains(&peer.workspace_id);
                let edge=pump.observe_receive(&peer.workspace_id,target.stable_namespace(),receive);
                let enabled_edge=edge.enabled;let reenabled=edge.reenabled;let explicit_resume=edge.resume_required;
                if explicit_resume {
                    let evidence=resume_remote_v2(app,&beichen,&scope,&target)?;
                    pdi_client::reset_remote_legacy_selection(app,&scope,&target,&evidence)?;
                    complete_remote_v2_resume(app,&beichen,&scope,&target,&evidence)?;
                    relay=false;
                    if let Some(edge)=pump.receive_edges.get_mut(&peer.workspace_id) {edge.2=false;}
                }
                if !relay && enabled_edge && !explicit_resume {
                    let preflight=native_operation(app,&beichen,&scope,Some(&target),None,"framework.pdi.activation.preflight",json!({}))?;
                    if reenabled && preflight.get("admission_blocked")==Some(&json!(true)) {
                        let evidence=resume_remote_v2(app,&beichen,&scope,&target)?;
                        pdi_client::reset_remote_legacy_selection(app,&scope,&target,&evidence)?;
                        complete_remote_v2_resume(app,&beichen,&scope,&target,&evidence)?;
                        if let Some(edge)=pump.receive_edges.get_mut(&peer.workspace_id) {edge.2=false;}
                    } else {match preflight.get("legacy_clear").and_then(Value::as_bool) {
                        Some(true)=> {
                            let evidence=prepare_remote_v3_activation(app,&beichen,&scope,&target,|| {
                                let stopped=invoke(app,&scope,&target,"pdi.stop_accepting",json!({"accepting":false}),true).map_err(|(code,_)|code)?;
                                if stopped.get("accepting")!=Some(&json!(false)) {return Err("beichen.framework_response_invalid");}
                                Ok(())
                            })?;
                            pdi_client::activate_v3(app,&scope,&target,evidence)?;
                            relay=true;
                        },
                        Some(false)=>crate::interconnect_debug::record("framework.pdi_activation",Some("workspace.legacy_settlement_required"),0,None,None),
                        None=>return Err("beichen.framework_response_invalid"),
                    }}
                }
                let cursor=pump.reproof_cursors.entry(peer.workspace_id.clone()).or_insert_with(||(target.stable_namespace().to_owned(),relay,None,WorkbenchFeedbackReproofCursor::default()));
                if cursor.0!=target.stable_namespace() || cursor.1!=relay {
                    *cursor=(target.stable_namespace().to_owned(),relay,None,WorkbenchFeedbackReproofCursor::default());
                }
                let root_reproof=reprove_accepted(app,&beichen,&scope,&target,relay,&mut cursor.2);
                let feedback_reproof=reprove_workbench_feedback(app,&beichen,&scope,Some(&target),
                    if relay {RELAY_ROUTE_VERSION} else {ROUTE_VERSION},&mut cursor.3);
                let reproof=root_reproof.and(feedback_reproof);
                let incoming=if relay {ingress_relay(app,&beichen,&scope,&target,receive,&mut pump.scope_status_unsupported,&mut pump.rejections)} else {
                    ingress(app,&identity,&beichen,&scope,&target,receive,&mut pump.stopped_sources,&mut pump.rejections)};
                reproof.and(incoming)
            })();
            if relay && (outbound==Err("workspace.legacy_settlement_required") || ingress==Err("workspace.legacy_settlement_required")) {
                pump.note_host_failure(&peer.workspace_id,"workspace.legacy_settlement_required");
            }
            // The original publisher's own_probe is the version deduplicator.
            // Appearance failure is independent of accepted chat settlement.
            if relay && connected.contains(&peer.workspace_id)
                && let Err((code,_))=pdi_client::publish_selected_remote_appearance(app,&scope,&target) {
                crate::interconnect_debug::record("framework.pdi_appearance",Some(code),0,None,None);
            }
            outbound.and(ingress)
        })();
        if let Err(code) = result {
            failure.get_or_insert(code);
            crate::interconnect_debug::record("framework.pdi_remote", Some(code), 0, None, None);
        }
    }
    failure.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_server::{PersonalConversationEventActor, PersonalConversationEventThread};
    #[test]
    fn host_legacy_resume_is_diagnostic_only_and_consumes_one_explicit_receive_edge() {
        let mut pump=RemotePersonalPump::default();
        assert!(pump.observe_receive("host-a","binding-a",true).enabled);
        pump.observe_receive("host-b","binding-b",true);
        pump.note_host_failure("host-a","remote.request_context_changed");
        assert!(!pump.receive_edges["host-a"].2);
        pump.note_host_failure("host-a","workspace.legacy_settlement_required");
        assert!(!pump.observe_receive("host-a","binding-a",true).resume_required);
        assert!(!pump.observe_receive("host-a","binding-a",false).resume_required);
        assert!(pump.observe_receive("host-a","binding-a",true).resume_required);
        assert!(!pump.observe_receive("host-a","binding-a",true).resume_required);
        assert!(!pump.receive_edges["host-b"].2);
        // A replaced native target cannot reuse the old diagnostic bit.
        let changed=pump.observe_receive("host-a","replaced-data-binding",true);
        assert!(changed.enabled && !changed.resume_required && !changed.reenabled);
    }
    fn fixture() -> PersonalConversationIssuedEventSource {
        let owner = "a".repeat(64);
        let device = "b".repeat(32);
        PersonalConversationIssuedEventSource {
            person_id: owner.clone(),
            device_id: device.clone(),
            source_workspace_id: "local".into(),
            event: PersonalConversationEvent {
                event_id: "c".repeat(32),
                actor: PersonalConversationEventActor {
                    kind: "user".into(),
                    account_id: native_device_principal_id(&owner, &device).unwrap(),
                    display_name: "Synthetic".into(),
                },
                conversation: PersonalConversationEventThread {
                    id: "d".repeat(32),
                    kind: "group".into(),
                },
                text: "test".into(),
                timestamp_ms: 1000,
            },
        }
    }
    #[test]
    fn remote_evidence_binds_same_root_exact_event_and_native_device_not_display_name() {
        let source = fixture();
        verify_source(source.clone(), &"a".repeat(64), &source.event.event_id).unwrap();
        assert!(verify_source(source.clone(), &"e".repeat(64), &source.event.event_id).is_err());
        assert!(verify_source(source.clone(), &"a".repeat(64), "other-event").is_err());
        let mut forged = source.clone();
        forged.device_id = "e".repeat(32);
        assert!(verify_source(forged, &"a".repeat(64), &source.event.event_id).is_err());
        let mut bot = source.clone();
        bot.event.actor.kind = "bot".into();
        bot.event.actor.account_id = "e".repeat(32);
        assert!(verify_source(bot.clone(), &"a".repeat(64), &source.event.event_id).is_ok());
        bot.event.actor.kind = "user".into();
        assert!(verify_source(bot, &"a".repeat(64), &source.event.event_id).is_err());
    }
}
