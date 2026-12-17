use super::*;

use crate::auth::AuthenticatedInterconnectScope;
use crate::interconnect_runtime::pdi::{register_native_request, with_native_owner};
use crate::interconnect_runtime::{DesktopInterconnectState, pdi_client};
use crate::beichen::{NativeServerCurrentRead, NativeServerCommitFence};
use serde::Serialize;
use std::time::{Duration,Instant};
use sha2::{Digest, Sha256};
use yichen_server::{
    PersonalConversationAiPublish, PersonalConversationAiReceipt, PersonalConversationEvent, PersonalConversationNativeEvent,
    PersonalConversationProfilePublish,
};

const ROUTE_VERSION: &str = "pdi.desktop.v1";
const RELAY_ROUTE_VERSION: &str = "pdi.desktop.v2";

#[path = "framework_connector_pdi_remote.rs"]
mod remote;

pub(crate) use remote::{RemotePersonalPump, remote_tick};
pub(crate) use crate::beichen::{NativePdiActivationEvidence,NativePdiLegacyResumeEvidence};

pub(crate) struct NativePdiStopConfirmation { scope_key: String }
impl NativePdiStopConfirmation {
    pub(crate) fn confirms(&self, receiver: &Value) -> bool {
        digest(&json!(["pdi.desktop.ack.scope.v1", receiver])).as_ref() == Ok(&self.scope_key)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AdmissionAckKey { scope_key:String, event_id:String, evidence_sha256:String }
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingAdmission { run_id:String, key:AdmissionAckKey, route:Value }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingAdmissions { scope_key:String, admission_blocked:bool, records:Vec<PendingAdmission>, next_cursor:Option<String> }

#[derive(Default)]
pub(crate) struct WorkbenchFeedbackReproofCursor {
    cursor:Option<String>,
    refresh_after:Option<Instant>,
}

impl WorkbenchFeedbackReproofCursor {
    fn refresh_due(&self, now:Instant) -> bool {
        self.refresh_after.is_none_or(|deadline| deadline<=now)
    }

    fn advance(&mut self, next_cursor:Option<String>, now:Instant) {
        self.cursor=next_cursor;
        // This only suppresses redundant recovery reads. Authority still lives in
        // the original 600-second map and every actual USE checks its native fence.
        self.refresh_after=if self.cursor.is_none() {Some(now+Duration::from_secs(540))} else {None};
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FeedbackReproofRecord {task_id:String,owner_run_id:String,run_id:String,route:Value,owner_event:Value}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FeedbackReproofPage {scope_key:String,records:Vec<FeedbackReproofRecord>,next_cursor:Option<String>}

fn receiver(scope: &AuthenticatedInterconnectScope, target: Option<&pdi_client::VerifiedPdiTarget>) -> Result<Value, &'static str> {
    let binding = match target {
        Some(target) => target.stable_namespace().to_owned(),
        None => digest(&json!(["pdi.desktop.local-source.v1", scope.native.owner_person_id, scope.native.device_id,
            scope.device_public_key, scope.native.personal_workspace_id, scope.profile.workspace_database_key()]))?,
    };
    Ok(json!({"version":1,"person_id":scope.native.owner_person_id,"device_id":scope.native.device_id,
        "source_workspace_id":scope.native.personal_workspace_id,"native_principal_id":scope.native.native_principal_id,
        "data_binding":binding,"host_workspace_id":target.map_or(scope.native.personal_workspace_id.as_str(), |t| t.workspace_id()),
        "host_device_id":target.map_or(scope.native.device_id.as_str(), |t| t.owner_device_id())}))
}

fn native_operation(app: &AppHandle, beichen: &DesktopBeichenState, scope: &AuthenticatedInterconnectScope,
    target: Option<&pdi_client::VerifiedPdiTarget>, message:Option<Value>, operation:&str, mut payload:Value) -> Result<Value, &'static str> {
    let selected=target.map(|target|pdi_client::capture_source_selection(app,scope,target).map(Arc::new)).transpose()?;
    let expected_version=message.as_ref().and_then(|value|value.get("route_version")).or_else(||payload.get("route_version"));
    if let (Some(selection),Some(version))=(&selected,expected_version) {
        if selection.is_relay()!=(version==RELAY_ROUTE_VERSION) {return Err("remote.request_context_changed");}
    }
    let selection_app=app.clone();let selection_target=target.cloned();let selection=selected.clone();
    let check_source_selection:NativeServerCurrentRead=Arc::new(move || {
        if let (Some(selection),Some(target))=(&selection,&selection_target) {selection.check_current(&selection_app,target)?;}
        Ok(())
    });
    let read_app = app.clone();
    let read_scope = scope.clone();
    let read_target = target.cloned();
    let read_selection=check_source_selection.clone();
    let read_current: NativeServerCurrentRead = Arc::new(move || {
        read_app.state::<DesktopIdentityState>().check_interconnect_scope(&read_scope)?;
        if read_app.state::<DesktopInterconnectState>().is_stopped() { return Err("interconnect.runtime_stopped"); }
        if let Some(target) = &read_target {
            let current = pdi_client::capture_verified_target(&read_app, &read_scope, target.workspace_id())?;
            if current.request_fence() != target.request_fence() { return Err("remote.request_context_changed"); }
        }
        (read_selection)()?;
        Ok(())
    });
    let commit_app = app.clone();
    let commit_scope = scope.clone();
    let commit_selection=check_source_selection.clone();
    let commit_current: NativeServerCommitFence = Arc::new(move |commit| {
        let identity = commit_app.state::<DesktopIdentityState>();
        let _guard = identity.enter_interconnect_commit(&commit_scope)?;
        if commit_app.state::<DesktopInterconnectState>().is_stopped() { return Err("interconnect.runtime_stopped"); }
        (commit_selection)()?;
        commit()
    });
    let trace = ipc::fresh_trace()?;
    let native_content=message.as_ref().map(|message|super::content_media::pdi(app,scope,target,message)).transpose()?.flatten();
    if let Some(content)=&native_content {
        payload.as_object_mut().ok_or("beichen.framework_ingress_rejected")?.insert("native_content".into(),content.clone());
    }
    let accepted=beichen.framework_native_pdi_operation(scope, receiver(scope,target)?, message, operation, payload,
        read_current, commit_current, check_source_selection, &trace).map_err(|error| {
            crate::interconnect_debug::record("framework.pdi_native",Some(&error.code),0,None,None);
            public_framework_failure_code(&error.code)
        })?;
    crate::interconnect_runtime::conversation_media_native::bind_received_bundle_run(app,scope,native_content.as_ref(),&accepted)?;
    Ok(accepted)
}

pub(crate) fn prepare_workbench_feedback(app:&AppHandle,beichen:&DesktopBeichenState,person:&str,
    task_id:&str,owner_run_id:&str,trusted_context:&Value)->Result<Option<String>,&'static str> {
    if trusted_context.get("source_adapter")!=Some(&json!("yichen_framework")) {return Ok(None);}
    let original=sidecar(beichen,person,"framework.pdi.workbench.owner.read",json!({"task_id":task_id,"owner_run_id":owner_run_id}))?;
    if original==json!({"is_pdi":false}) {return Ok(None);}
    let invalid="beichen.framework_feedback_scope_invalid";
    let object=original.as_object().filter(|value|value.len()==4 && value.get("is_pdi")==Some(&json!(true))).ok_or(invalid)?;
    let owner=object.get("owner_event").ok_or(invalid)?;
    for (key,path) in [("source_adapter","/source/adapter"),("source_instance_id","/source/instance_id"),
        ("actor_external_id","/actor/external_id"),("session_id","/session/session_id")] {
        if trusted_context.get(key)!=owner.pointer(path) {return Err(invalid);}
    }
    let scope=app.state::<DesktopIdentityState>().authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    if scope.native.owner_person_id!=person {return Err("remote.request_context_changed");}
    let frozen=owner.pointer("/source/metadata/pdi_native_receiver").ok_or(invalid)?;
    let host=frozen.get("host_workspace_id").and_then(Value::as_str).ok_or(invalid)?;
    let local=host==scope.native.personal_workspace_id && frozen["host_device_id"]==scope.native.device_id;
    let target=if local {None} else {Some(pdi_client::capture_verified_target(app,&scope,host)?)};
    if receiver(&scope,target.as_ref())?!=*frozen {return Err(invalid);}
    let route=object.get("route").ok_or(invalid)?;
    let message=reprove_message(app,&scope,target.as_ref(),route)?;
    let mut request=json!({"task_id":task_id,"owner_run_id":owner_run_id,"owner_event":owner});
    match object.get("feedback_run_id") {
        Some(Value::Null)=>{},
        Some(Value::String(run)) if !run.is_empty()=> {request["run_id"]=json!(run);},
        _=>return Err(invalid),
    }
    let captured=native_operation(app,beichen,&scope,target.as_ref(),Some(message),"framework.pdi.workbench.prepare",request)?;
    Ok(Some(captured.get("native_feedback_ref").and_then(Value::as_str).ok_or(invalid)?.to_owned()))
}

fn reprove_message(app:&AppHandle,scope:&AuthenticatedInterconnectScope,target:Option<&pdi_client::VerifiedPdiTarget>,
    route:&Value)->Result<Value,&'static str> {
    if let Some(target)=target {return remote::reprove_message(app,scope,target,route);}
    if route["route_version"]!=ROUTE_VERSION {return Err("beichen.framework_ack_scope_invalid");}
    let event=route["event_id"].as_str().ok_or("beichen.framework_ack_scope_invalid")?;
    let now=ipc::unix_time_ms()?;
    let issued=with_native_owner(app,scope,|store,principal,admission|store.personal_local_event_source(principal,admission,event,now))
        .map_err(|(code,_)|code)?;
    let message=message_payload(&scope.native.personal_workspace_id,&scope.native.device_id,&issued);
    if route_for(&message)?!=*route {return Err("beichen.framework_ack_scope_invalid");}
    Ok(message)
}

fn pending_admissions(app:&AppHandle, beichen:&DesktopBeichenState, scope:&AuthenticatedInterconnectScope,
    target:Option<&pdi_client::VerifiedPdiTarget>) -> Result<PendingAdmissions, &'static str> {
    admission_page(app,beichen,scope,target,ROUTE_VERSION,"framework.pdi.acks.pending",None)
}

fn admission_page(app:&AppHandle,beichen:&DesktopBeichenState,scope:&AuthenticatedInterconnectScope,
    target:Option<&pdi_client::VerifiedPdiTarget>,version:&str,operation:&str,cursor:Option<&str>) -> Result<PendingAdmissions,&'static str> {
    let page:PendingAdmissions = serde_json::from_value(native_operation(app,beichen,scope,target,None,
        operation,json!({"limit":40,"cursor":cursor,"route_version":version}))?).map_err(|_| "beichen.framework_response_invalid")?;
    let expected = digest(&json!([if version==RELAY_ROUTE_VERSION {"pdi.desktop.ack.scope.v2"} else {"pdi.desktop.ack.scope.v1"}, receiver(scope,target)?]))?;
    verify_pending(&page,&expected)?;
    Ok(page)
}

fn verify_pending(page:&PendingAdmissions, scope_key:&str) -> Result<(), &'static str> {
    let mut runs = std::collections::BTreeSet::new();
    let mut events = std::collections::BTreeSet::new();
    if page.scope_key != scope_key || page.records.len() > 40 { return Err("beichen.framework_ack_scope_invalid"); }
    for record in &page.records {
        let event_key=if record.route["route_version"]==RELAY_ROUTE_VERSION {digest(&record.route["delivery"])?} else {record.key.event_id.clone()};
        if record.run_id.is_empty() || !runs.insert(&record.run_id) || !events.insert(event_key)
            || record.key.scope_key != scope_key || record.route.get("event_id") != Some(&json!(record.key.event_id))
            || record.key.evidence_sha256 != digest(&record.route)? { return Err("beichen.framework_ack_scope_invalid"); }
    }
    Ok(())
}

fn confirmed_subset(records:&[PendingAdmission], ids:&[String]) -> Result<Vec<Value>, &'static str> {
    let mut seen = std::collections::BTreeSet::new();
    ids.iter().map(|id| {
        if !seen.insert(id) { return Err("beichen.framework_ack_subset_invalid"); }
        let record = records.iter().find(|record| record.key.event_id == *id).ok_or("beichen.framework_ack_subset_invalid")?;
        Ok(json!({"run_id":record.run_id,"key":record.key}))
    }).collect()
}

fn persist_ack_subset(app:&AppHandle, beichen:&DesktopBeichenState, scope:&AuthenticatedInterconnectScope,
    target:Option<&pdi_client::VerifiedPdiTarget>, records:&[PendingAdmission], ids:&[String]) -> Result<(), &'static str> {
    let confirmations = confirmed_subset(records,ids)?;
    persist_confirmations(app,beichen,scope,target,ROUTE_VERSION,confirmations)
}

fn persist_confirmations(app:&AppHandle,beichen:&DesktopBeichenState,scope:&AuthenticatedInterconnectScope,
    target:Option<&pdi_client::VerifiedPdiTarget>,version:&str,confirmations:Vec<Value>) -> Result<(),&'static str> {
    if confirmations.is_empty() { return Ok(()); }
    let runs:Vec<_> = confirmations.iter().map(|value| value["run_id"].clone()).collect();
    let result = native_operation(app,beichen,scope,target,None,"framework.pdi.acks.confirmed",json!({"confirmations":confirmations,"route_version":version}))?;
    if result.get("confirmed_run_ids") != Some(&json!(runs)) { return Err("beichen.framework_ack_subset_invalid"); }
    Ok(())
}

fn recover_local_ack(app:&AppHandle, beichen:&DesktopBeichenState, scope:&AuthenticatedInterconnectScope,
    now:u64) -> Result<bool, &'static str> {
    let page = pending_admissions(app,beichen,scope,None)?;
    let ids:Vec<_> = page.records.iter().map(|record| record.key.event_id.clone()).collect();
    for record in &page.records {
        let source = with_native_owner(app,scope,|store,principal,admission|
            store.personal_local_event_source(principal,admission,&record.key.event_id,now)).map_err(|(code,_)|code)?;
        if route_for(&message_payload(&scope.native.personal_workspace_id,&scope.native.device_id,&source))? != record.route {
            return Err("beichen.framework_ack_scope_invalid");
        }
    }
    if !ids.is_empty() {
        let ack = with_native_owner(app,scope,|store,principal,admission|store.personal_ack(principal,admission,&ids,now))
            .map_err(|(code,_)|code)?;
        persist_ack_subset(app,beichen,scope,None,&page.records,&ack.acknowledged_event_ids)?;
    }
    Ok(page.admission_blocked)
}

fn reprove_local_accepted(app:&AppHandle,beichen:&DesktopBeichenState,scope:&AuthenticatedInterconnectScope,
    cursor:&mut Option<(String,Option<String>,WorkbenchFeedbackReproofCursor)>,now:u64)->Result<(),&'static str> {
    let binding=digest(&receiver(scope,None)?)?;
    if cursor.as_ref().is_none_or(|(current,_,_)|current!=&binding) {*cursor=Some((binding,None,WorkbenchFeedbackReproofCursor::default()));}
    let cursors=cursor.as_mut().ok_or("beichen.framework_response_invalid")?;
    let page=admission_page(app,beichen,scope,None,ROUTE_VERSION,"framework.pdi.accepted.read",cursors.1.as_deref())?;
    for record in &page.records {
        let source=with_native_owner(app,scope,|store,principal,admission|
            store.personal_local_event_source(principal,admission,&record.key.event_id,now)).map_err(|(code,_)|code)?;
        let message=message_payload(&scope.native.personal_workspace_id,&scope.native.device_id,&source);
        if route_for(&message)?!=record.route {return Err("beichen.framework_ack_scope_invalid");}
        let result=native_operation(app,beichen,scope,None,Some(message),"framework.pdi.run.rebind",json!({"run_id":record.run_id}))?;
        if result.get("rebound")!=Some(&json!(true)) || result.get("run_id")!=Some(&json!(record.run_id)) {
            return Err("beichen.framework_response_invalid");
        }
    }
    cursors.1=page.next_cursor;
    reprove_workbench_feedback(app,beichen,scope,None,ROUTE_VERSION,&mut cursors.2)
}

fn reprove_workbench_feedback(app:&AppHandle,beichen:&DesktopBeichenState,scope:&AuthenticatedInterconnectScope,
    target:Option<&pdi_client::VerifiedPdiTarget>,version:&str,cursor:&mut WorkbenchFeedbackReproofCursor)->Result<(),&'static str> {
    if !cursor.refresh_due(Instant::now()) {return Ok(());}
    let page:FeedbackReproofPage=serde_json::from_value(native_operation(app,beichen,scope,target,None,
        "framework.pdi.workbench.accepted.read",json!({"route_version":version,"limit":40,"cursor":cursor.cursor}))?)
        .map_err(|_|"beichen.framework_response_invalid")?;
    let expected=digest(&json!([if version==RELAY_ROUTE_VERSION {"pdi.desktop.ack.scope.v2"} else {"pdi.desktop.ack.scope.v1"},receiver(scope,target)?]))?;
    let mut seen=std::collections::BTreeSet::new();
    if page.scope_key!=expected || page.records.len()>40 {return Err("beichen.framework_feedback_scope_invalid");}
    for record in &page.records {
        if record.task_id.is_empty() || record.owner_run_id.is_empty() || record.run_id.is_empty() || !seen.insert(&record.run_id)
            || record.route["route_version"]!=version {return Err("beichen.framework_feedback_scope_invalid");}
        let message=reprove_message(app,scope,target,&record.route)?;
        let result=native_operation(app,beichen,scope,target,Some(message),"framework.pdi.workbench.run.rebind",
            json!({"task_id":record.task_id,"owner_run_id":record.owner_run_id,"run_id":record.run_id,"owner_event":record.owner_event}))?;
        if result.get("rebound")!=Some(&json!(true)) || result.get("run_id")!=Some(&json!(record.run_id)) {return Err("beichen.framework_response_invalid");}
    }
    if page.next_cursor.is_some() && page.records.last().is_none_or(|record|Some(&record.run_id)!=page.next_cursor.as_ref()) {
        return Err("beichen.framework_feedback_scope_invalid");
    }
    cursor.advance(page.next_cursor,Instant::now());
    Ok(())
}

pub(crate) fn prepare_remote_v3_activation(app:&AppHandle, beichen:&DesktopBeichenState,
    scope:&AuthenticatedInterconnectScope, target:&pdi_client::VerifiedPdiTarget,
    stop_legacy:impl FnOnce()->Result<(), &'static str>) -> Result<NativePdiActivationEvidence, &'static str> {
    let _work = register_native_request(app)?;
    native_operation(app,beichen,scope,Some(target),None,"framework.pdi.activation.prepare",json!({}))?;
    stop_legacy()?;
    let stopped = NativePdiStopConfirmation { scope_key:digest(&json!(["pdi.desktop.ack.scope.v1",receiver(scope,Some(target))?]))? };
    remote::recover_ack(app,beichen,scope,target)?;
    let result = native_operation(app,beichen,scope,Some(target),None,"framework.pdi.activation.inventory",json!({}))?;
    let reference = result.get("native_activation_ref").and_then(Value::as_str).ok_or("beichen.framework_response_invalid")?;
    beichen.pdi_activation_evidence(reference,scope,Some(&stopped))
}

pub(crate) fn restore_remote_v3_activation(app:&AppHandle,beichen:&DesktopBeichenState,
    scope:&AuthenticatedInterconnectScope,target:&pdi_client::VerifiedPdiTarget) -> Result<Option<NativePdiActivationEvidence>, &'static str> {
    let result=native_operation(app,beichen,scope,Some(target),None,"framework.pdi.activation.restore_v3",json!({}))?;
    match result.get("has_accepted_v3").and_then(Value::as_bool) {
        Some(false)=>Ok(None),
        Some(true)=> {
            let reference=result.get("native_activation_ref").and_then(Value::as_str).ok_or("beichen.framework_response_invalid")?;
            Ok(Some(beichen.pdi_activation_evidence(reference,scope,None)?))
        },
        None=>Err("beichen.framework_response_invalid"),
    }
}

pub(crate) fn resume_remote_v2(app:&AppHandle,beichen:&DesktopBeichenState,scope:&AuthenticatedInterconnectScope,
    target:&pdi_client::VerifiedPdiTarget) -> Result<NativePdiLegacyResumeEvidence, &'static str> {
    let result=native_operation(app,beichen,scope,Some(target),None,"framework.pdi.activation.resume_evidence",json!({}))?;
    let reference=result.get("native_resume_ref").and_then(Value::as_str).ok_or("beichen.framework_response_invalid")?;
    beichen.pdi_legacy_resume_evidence(reference,scope)
}

pub(crate) fn complete_remote_v2_resume(app:&AppHandle,beichen:&DesktopBeichenState,scope:&AuthenticatedInterconnectScope,
    target:&pdi_client::VerifiedPdiTarget,evidence:&NativePdiLegacyResumeEvidence) -> Result<(), &'static str> {
    if pdi_client::relay_source_active(app,scope,target)? {return Err("remote.request_context_changed");}
    let result=native_operation(app,beichen,scope,Some(target),None,"framework.pdi.activation.resume_v2",
        json!({"resume_ref":evidence.reference()}))?;
    if result.get("admission_blocked")!=Some(&json!(false)) {return Err("beichen.framework_response_invalid");}
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delivery {
    response_id: String,
    lease_token: String,
    route: Value,
    publication: PersonalConversationAiPublish,
    #[serde(default)]
    media_sources: Vec<crate::interconnect_runtime::conversation_media_native::LocalConversationMediaSource>,
}

fn digest(value: &Value) -> Result<String, &'static str> {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(object) => {
                let mut keys: Vec<_> = object.keys().collect();
                keys.sort();
                Value::Object(
                    keys.into_iter()
                        .map(|key| (key.clone(), sorted(&object[key])))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            _ => value.clone(),
        }
    }
    let bytes =
        serde_json::to_vec(&sorted(value)).map_err(|_| "beichen.framework_response_invalid")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn message_payload(
    workspace_id: &str,
    host_device_id: &str,
    source: &PersonalConversationNativeEvent,
) -> Value {
    event_payload(workspace_id, host_device_id, source.source_workspace_id(), source.device_id(), source.event())
}

fn event_payload(workspace_id: &str, host_device_id: &str, source_workspace_id: &str,
    source_device_id: &str, event: &PersonalConversationEvent) -> Value {
    json!({
        "route_version": ROUTE_VERSION, "workspace_id": workspace_id, "host_device_id": host_device_id,
        "source_workspace_id": source_workspace_id, "source_device_id": source_device_id,
        "account_id": event.actor.account_id, "account_name": event.actor.display_name,
        "actor_kind": event.actor.kind, "conversation_id": event.conversation.id,
        "conversation_kind": event.conversation.kind, "event_id": event.event_id,
        "text": event.text, "timestamp_ms": event.timestamp_ms,
    })
}

fn route_for(payload: &Value) -> Result<Value, &'static str> {
    if payload.get("route_version")==Some(&json!(RELAY_ROUTE_VERSION)) {
        let mut route=serde_json::Map::new();
        for key in ["route_version","workspace_id","host_source_ref","account_id","actor_kind","conversation_id","conversation_kind",
            "event_id","origin","delivery"] {route.insert(key.into(),payload.get(key).cloned().ok_or("beichen.framework_response_invalid")?);}
        route.insert("event_sha256".into(),json!(digest(payload)?));
        return Ok(Value::Object(route));
    }
    let mut route = serde_json::Map::new();
    for key in [
        "route_version",
        "workspace_id",
        "host_device_id",
        "source_workspace_id",
        "source_device_id",
        "event_id",
        "account_id",
        "actor_kind",
        "conversation_id",
        "conversation_kind",
    ] {
        route.insert(
            key.into(),
            payload
                .get(key)
                .cloned()
                .ok_or("beichen.framework_response_invalid")?,
        );
    }
    route.insert("event_sha256".into(), json!(digest(payload)?));
    Ok(Value::Object(route))
}

fn publication_id(route: &Value, response_id: &str) -> Result<String, &'static str> {
    Ok(format!(
        "pdi-desktop-{}",
        digest(&json!([
            ROUTE_VERSION,
            route["workspace_id"],
            route["host_device_id"],
            route["source_workspace_id"],
            route["source_device_id"],
            route["event_id"],
            response_id,
        ]))?
    ))
}

fn native_publication(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    delivery: &Delivery,
    now: u64,
) -> Result<PersonalConversationAiReceipt, (&'static str, bool)> {
    let source = with_native_owner(app, scope, |store, principal, admission| {
        store.personal_local_event_source(principal, admission, &delivery.publication.event_id, now)
    })?;
    let route = route_for(&message_payload(
        &scope.native.personal_workspace_id,
        &scope.native.device_id,
        &source,
    ))
    .map_err(|code| (code, false))?;
    if delivery.route != route
        || publication_id(&route, &delivery.response_id).map_err(|code| (code, false))?
            != delivery.publication.publication_id
        || delivery.publication.conversation_id != source.event().conversation.id
        || digest(&delivery.publication.output).map_err(|code| (code, false))?
            != delivery.publication.output_sha256
    {
        return Err(("workspace.idempotency_conflict", false));
    }
    let saved = with_native_owner(app, scope, |store, principal, admission| {
        store.personal_ai_receipt(
            principal,
            admission,
            &delivery.publication.publication_id,
            now,
        )
    })?;
    let receipt = match saved {
        PersonalConversationAiReceipt::Published { .. } => saved,
        PersonalConversationAiReceipt::NotFound { .. } => {
            if delivery.publication.output.get("version").and_then(Value::as_u64) == Some(1) {
                let output: yichen_contracts::PdiConversationContentOutputV1 =
                    serde_json::from_value(delivery.publication.output.clone())
                        .map_err(|_| ("workspace.invalid_request", false))?;
                output.validate().map_err(|_| ("workspace.invalid_request", false))?;
                crate::interconnect_runtime::conversation_media_native::prepare_personal_ai_content_media(
                    app, scope, &delivery.publication.conversation_id, &delivery.response_id,
                    &delivery.publication.event_id, &output.content, &delivery.media_sources, now,
                )?;
                with_native_owner(app, scope, |store, principal, admission| {
                    store.personal_native_ai_publish_content(principal, admission, &delivery.publication,
                        &delivery.response_id, now)
                })?
            } else {
                if !delivery.media_sources.is_empty() {
                    return Err(("workspace.invalid_request", false));
                }
                with_native_owner(app, scope, |store, principal, admission| {
                    store.personal_ai_publish(principal, admission, &delivery.publication, now)
                })?
            }
        }
    };
    if !matching_receipt(
        &receipt,
        &delivery.publication,
        &scope.native.personal_workspace_id,
        &scope.native.device_id,
    ) {
        return Err(("workspace.idempotency_conflict", false));
    }
    if delivery.publication.output.get("version").and_then(Value::as_u64)==Some(1) {
        let output:yichen_contracts::PdiConversationContentOutputV1=serde_json::from_value(delivery.publication.output.clone()).map_err(|_|("workspace.invalid_request",false))?;
        output.validate().map_err(|_|("workspace.invalid_request",false))?;
        let native=crate::interconnect_runtime::conversation_media_native::ai_content_source_key(&scope.native.personal_workspace_id,&delivery.publication.conversation_id,
            &yichen_contracts::ConversationMediaPublicationV1::NativeReply {response_id:delivery.response_id.clone()}).map_err(|code|(code,false))?;
        crate::interconnect_runtime::conversation_media_native::complete_ai_content_publication(app,scope,&output.content,&native,now);
    }
    Ok(receipt)
}

fn matching_receipt(
    receipt: &PersonalConversationAiReceipt,
    publication: &PersonalConversationAiPublish,
    workspace_id: &str,
    device_id: &str,
) -> bool {
    match receipt {
        PersonalConversationAiReceipt::Published { receipt } => {
            receipt.publication_id == publication.publication_id
                && receipt.source_workspace_id == workspace_id
                && receipt.source_device_id == device_id
                && receipt.event_id == publication.event_id
                && receipt.conversation_id == publication.conversation_id
                && receipt.output_sha256 == publication.output_sha256
        }
        PersonalConversationAiReceipt::NotFound { .. } => false,
    }
}

fn run_phases(
    outbound: impl FnOnce() -> Result<(), &'static str>,
    ingress: impl FnOnce() -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let outbound = outbound();
    let ingress = ingress();
    outbound.and(ingress)
}

fn drain_outbound(
    app: &AppHandle,
    identity: &DesktopIdentityState,
    beichen: &DesktopBeichenState,
    scope: &AuthenticatedInterconnectScope,
    now: u64,
) -> Result<(), &'static str> {
    let workspace_id = &scope.native.personal_workspace_id;
    let device_id = &scope.native.device_id;
    let owner_id = &scope.native.owner_person_id;
    identity.check_interconnect_scope(scope)?;
    let claimed = sidecar(
        beichen,
        owner_id,
        "framework.pdi.responses.claim",
        json!({"workspace_id": workspace_id, "host_device_id": device_id, "limit": 4}),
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
        let (status, receipt) = match native_publication(app, scope, &delivery, now) {
            Ok(receipt) => ("delivered", Some(receipt)),
            Err(("workspace.invalid_request" | "workspace.idempotency_conflict"
                | "beichen.framework_response_invalid" | "beichen.attachment_payload_invalid"
                | "transfer.reference_rejected" | "transfer.storage_integrity", false)) => {
                ("failed", None)
            }
            Err(_) => ("publication_uncertain", None),
        };
        identity.check_interconnect_scope(scope)?;
        sidecar(
            beichen,
            owner_id,
            "framework.pdi.responses.settle",
            json!({"workspace_id": workspace_id, "host_device_id": device_id,
                "response_id": delivery.response_id, "lease_token": delivery.lease_token,
                "status": status, "receipt": receipt}),
        )?;
    }
    Ok(())
}

pub(super) fn tick(
    app: &AppHandle,
    identity: &DesktopIdentityState,
    beichen: &DesktopBeichenState,
    _postgres: &DesktopPostgresState,
    scope: &AuthenticatedInterconnectScope,
    profile_cache: &mut Option<FrameworkPublicProfile>,
    reproof_cursor: &mut Option<(String,Option<String>,WorkbenchFeedbackReproofCursor)>,
    rejections: &mut IngressCooldown,
    now: u64,
) -> Result<(), &'static str> {
    let _request = register_native_request(app)?;
    let owner_id = &scope.native.owner_person_id;
    let workspace_id = &scope.native.personal_workspace_id;
    let device_id = &scope.native.device_id;
    // Drain accepted work before any profile or new-input operation.
    // A slow or failing ingress cannot strand an older publication lease.
    run_phases(
        || drain_outbound(app, identity, beichen, scope, now),
        || {
            let reproof=reprove_local_accepted(app,beichen,scope,reproof_cursor,now);
            let ingress=(|| {
            identity.check_interconnect_scope(scope)?;
            let settings = sidecar(beichen, owner_id, "framework.settings.read", json!({}))?;
            let accepting = settings
                .get("join_connected_servers")
                .and_then(Value::as_bool)
                .ok_or("beichen.framework_response_invalid")?;
            if !accepting {
                let stopped=with_native_owner(app,scope,|store,principal,admission|store.personal_stop_accepting(principal,admission,now))
                    .map(|_|()).map_err(|(code,_)|code);
                let acknowledged=recover_local_ack(app,beichen,scope,now).map(|_|());
                return stopped.and(acknowledged);
            }
            if recover_local_ack(app,beichen,scope,now)? {
                with_native_owner(app,scope,|store,principal,admission|store.personal_stop_accepting(principal,admission,now))
                    .map_err(|(code,_)|code)?;
                return Ok(());
            }
            identity.check_interconnect_scope(scope)?;
            let projection = sidecar(
                beichen,
                owner_id,
                "framework.profile.read",
                json!({
                    "known_revision": profile_cache.as_ref().map(|profile| &profile.revision),
                }),
            )?;
            if projection.get("not_modified").and_then(Value::as_bool) != Some(true) {
                *profile_cache = Some(
                    serde_json::from_value(projection)
                        .map_err(|_| "beichen.framework_profile_invalid")?,
                );
            }
            let profile = profile_cache
                .as_ref()
                .ok_or("beichen.framework_profile_invalid")?;
            // Legacy appearance may change without advancing the governed persona
            // revision; freeze the actual public appearance into this opaque revision.
            let profile_request = PersonalConversationProfilePublish {
                revision: format!(
                    "desktop-{}",
                    digest(&json!([
                        profile.revision,
                        profile.display_name,
                        profile.avatar_data_url,
                    ]))?
                ),
                display_name: profile.display_name.clone(),
                avatar_data_url: profile.avatar_data_url.clone(),
            };
            with_native_owner(app, scope, |store, principal, admission| {
                store.personal_profile_publish(principal, admission, &profile_request, now)
            })
            .map(|_| ())
            .map_err(|(code, _)| code)?;
            with_native_owner(app, scope, |store, principal, admission| {
                store.personal_set_accepting(principal, admission, true, now)
            })
            .map_err(|(code, _)| code)?;
            let events = with_native_owner(app, scope, |store, principal, admission| {
                store.personal_pull(principal, admission, None, 8, now)
            })
            .map_err(|(code, _)| code)?
            .events;
            let submitted = rejections.personal_batch(workspace_id, &events,
                |event| (&event.conversation.id, &event.event_id), |event| {
                let source = with_native_owner(app, scope, |store, principal, admission| {
                    store.personal_local_event_source(principal, admission, &event.event_id, now)
                })
                .map_err(|(code, _)| code)?;
                if source.event() != event {
                    return Err("beichen.framework_ingress_rejected");
                }
                identity.check_interconnect_scope(scope)?;
                let result = native_operation(app,beichen,scope,None,Some(message_payload(workspace_id,device_id,&source)),
                    "framework.pdi.message.submit",json!({}))?;
                if result.get("accepted") != Some(&Value::Bool(true))
                    || result.get("accepted_event_ids") != Some(&json!([event.event_id]))
                {
                    return Err("beichen.framework_ingress_rejected");
                }
                Ok(())
            });
            submitted.and(recover_local_ack(app,beichen,scope,now).map(|_| ()))
            })();
            reproof.and(ingress)
        },
    )
}

#[cfg(test)]
#[path = "framework_connector_pdi_tests.rs"]
mod tests;
