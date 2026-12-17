use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    ConversationSessionAuthorityV1, ConversationSessionCloseRequestV1,
    ConversationSessionCreateRequestV1, ConversationSessionListRequestV1,
    ConversationSessionMutationReceiptV1, ConversationSessionPageV1, ConversationSessionRefV1,
    ConversationSessionRenameRequestV1, ConversationSessionTargetV1,
    RemoteRequestEffect, SERVER_CONVERSATION_MAX_BODY_BYTES, SERVER_CONVERSATION_MAX_BODY_CHARS,
    WorkspaceRemoteCapabilityInvokeRequest, WorkspaceRemoteCapabilityInvokeResult,
};
use yichen_server::{
    PostgresConversationStore, PostgresMembershipStore, ServerConversationErrorKind,
    ServerOwnerRecord,
};
use yichen_xingshi_runtime::{
    BEICHEN_NATIVE_STABLE_ENDPOINT, BindVerifiedChannelAccountRequest,
    RuntimeIdentityResolveRequest, XingshiFormalErrorKind, YICHEN_NATIVE_INGRESS_DOMAIN,
};

use crate::auth::{DesktopIdentityState, native_device_principal_id};
use crate::beichen::DesktopBeichenState;
use crate::ipc;
use crate::postgres::DesktopPostgresState;
use crate::server_runtime_material::{DesktopServerRootCondition, DesktopServerRuntimeMaterial};

#[path = "framework_connector_pdi.rs"]
pub(crate) mod pdi;
#[path = "framework_connector_media.rs"]
mod content_media;

#[derive(Clone, Deserialize)]
pub(crate) struct FrameworkPublicProfile {
    pub display_name: String,
    pub avatar_data_url: Option<String>,
    pub revision: Value,
}

#[derive(Deserialize)]
pub(crate) struct FrameworkDelivery {
    pub(crate) response_id: String,
    pub(crate) lease_token: String,
    pub(crate) conversation_id: String,
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) live_body: bool,
    #[serde(default)]
    pub(crate) segments: Vec<FrameworkDeliverySegment>,
    #[serde(default)]
    pub(crate) transport: Option<String>,
    #[serde(default)]
    pub(crate) account_id: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct FrameworkDeliverySegment {
    pub(crate) publication_id: String,
    pub(crate) ordinal: u64,
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) content: Option<yichen_contracts::ConversationContentV1>,
    #[serde(default)]
    pub(crate) media_sources: Vec<crate::interconnect_runtime::conversation_media_native::LocalConversationMediaSource>,
}

fn settle_local_personal_media(app:&AppHandle,identity:&DesktopIdentityState,beichen:&DesktopBeichenState,
    scope:&crate::auth::AuthenticatedInterconnectScope,claimed:Value,now:u64)->Result<(),&'static str>{
    let deliveries:Vec<FrameworkDelivery>=serde_json::from_value(claimed.get("deliveries").cloned()
        .ok_or("beichen.framework_response_invalid")?).map_err(|_|"beichen.framework_response_invalid")?;
    for delivery in deliveries {
        if delivery.transport.as_deref()!=Some("personal") || !delivery.account_id.as_deref().is_some_and(|account|
            valid_lower_hex(account,64) && (delivery.conversation_id==account || valid_framework_session_id(&delivery.conversation_id)))
            ||delivery.segments.is_empty(){return Err("beichen.framework_response_invalid");}
        identity.check_interconnect_scope(scope)?;
        let result=(||{
            let mut receipts=Vec::new();
            for segment in &delivery.segments {
                let content=segment.content.as_ref().ok_or("beichen.framework_response_invalid")?;
                let key=crate::interconnect_runtime::conversation_media_native::ai_content_source_key(&scope.native.personal_workspace_id,&delivery.conversation_id,
                    &yichen_contracts::ConversationMediaPublicationV1::NativeReply {response_id:segment.publication_id.clone()})?;
                crate::interconnect_runtime::conversation_media_native::archive_content_sources(app,scope,content,&segment.media_sources,&key,now)?;
                receipts.push(json!({"ordinal":segment.ordinal,"platform_message_id":segment.publication_id}));
            }
            Ok::<_,&'static str>(receipts)
        })();
        let (status,receipts,error)=match result {
            Ok(receipts)=>("delivered",receipts,None),
            Err(code)=>(if matches!(code,"beichen.framework_response_invalid"|"beichen.attachment_payload_invalid"|"transfer.reference_rejected"|"transfer.storage_integrity"){"failed"}else{"publication_uncertain"},Vec::new(),Some(code)),
        };
        identity.check_interconnect_scope(scope)?;
        let settled=sidecar(beichen,&scope.native.owner_person_id,"framework.responses.settle",json!({"response_id":delivery.response_id,
            "lease_token":delivery.lease_token,"status":status,"segments":receipts,"error_code":error}))?;
        if settled.get("status")==Some(&json!("delivered")) {
            for segment in &delivery.segments {
                if let Some(content)=&segment.content {
                    let key=crate::interconnect_runtime::conversation_media_native::ai_content_source_key(&scope.native.personal_workspace_id,&delivery.conversation_id,
                        &yichen_contracts::ConversationMediaPublicationV1::NativeReply {response_id:segment.publication_id.clone()})?;
                    crate::interconnect_runtime::conversation_media_native::complete_ai_content_publication(app,scope,content,&key,now);
                }
            }
        }
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct FrameworkPump {
    owner_id: Option<String>,
    owner_epoch: Option<String>,
    profile: Option<FrameworkPublicProfile>,
    personal_rejections: IngressCooldown,
    server_rejections: IngressCooldown,
    personal_pdi_reproof_cursor: Option<(String,Option<String>,pdi::WorkbenchFeedbackReproofCursor)>,
    received_cache_cursor:Option<String>,
    chart_source_cursor:Option<String>,
    received_cache_after:u64,
}

// A rejected capture remains pending at its source. Throttle only that exact
// event, never the publisher, ACK recovery or a transient transport error.
#[derive(Default)]
pub(crate) struct IngressCooldown {
    until: BTreeMap<(String, String), std::time::Instant>,
}

impl IngressCooldown {
    pub(crate) fn submit(
        &mut self, source: &str, event: &str, now: std::time::Instant,
        run: impl FnOnce() -> Result<(), &'static str>,
    ) -> Result<bool, &'static str> {
        self.until.retain(|_, deadline| *deadline > now);
        let key = (source.to_owned(), event.to_owned());
        if self.until.contains_key(&key) {
            return Ok(false);
        }
        let result = run();
        if result == Err("beichen.framework_ingress_rejected") && self.until.len() < 128 {
            self.until.insert(key, now + std::time::Duration::from_secs(30));
        }
        result.map(|()| true)
    }

    // Personal ACKs are per event. Keep order within the failed conversation
    // while allowing other conversations in this batch to proceed.
    fn personal_batch<T>(
        &mut self, source: &str, events: &[T],
        key: impl Fn(&T) -> (&str, &str),
        mut submit: impl FnMut(&T) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let mut blocked = std::collections::BTreeSet::new();
        let mut result = Ok(());
        for item in events {
            let (thread, event) = key(item);
            if blocked.contains(thread) {
                continue;
            }
            match self.submit(source, event, std::time::Instant::now(), || submit(item)) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(code @ "beichen.framework_ingress_rejected") => result = Err(code),
                Err(other) => return Err(other),
            }
            blocked.insert(thread);
        }
        result
    }
}

fn chart_maintenance_cursor(value: Value) -> Result<Option<String>, &'static str> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Outcome { version:u16, cursor:Option<String>, examined:u32, removed:u32, protected:u32 }
    if value.as_object().is_none_or(|fields| fields.len() != 5 || !fields.contains_key("cursor")) {
        return Err("beichen.data_chart.maintenance_invalid");
    }
    let value: Outcome = serde_json::from_value(value).map_err(|_| "beichen.data_chart.maintenance_invalid")?;
    if value.version != 1 || value.examined > 8 || value.protected > value.examined
        || value.cursor.as_ref().is_some_and(|cursor| cursor.len() != 64
            || !cursor.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))) {
        return Err("beichen.data_chart.maintenance_invalid");
    }
    let _ = value.removed;
    Ok(value.cursor)
}

const OWNER_CHANNEL_BIND_RETRY_LIMIT: usize = 2;

fn server_owner_channel_scope_matches(
    owner: &ServerOwnerRecord,
    workspace_id: &str,
    person_id: &str,
    identity_public_key: &str,
    device_id: &str,
    device_public_key: &str,
) -> bool {
    owner.workspace_id == workspace_id
        && owner.person_id == person_id
        && owner.identity_public_key == identity_public_key
        && owner.device_id == device_id
        && owner.device_public_key == device_public_key
}

/// Only the authenticated local server owner is eligible for automatic association.
/// Other members keep their server-issued accounts and require explicit M2 binding.
pub(crate) fn bind_local_server_owner_channel(
    identity: &DesktopIdentityState,
    postgres: &DesktopPostgresState,
    membership: &PostgresMembershipStore,
    server_workspace_id: &str,
    now: u64,
) -> Result<(), &'static str> {
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let owner = membership
        .owner(server_workspace_id)
        .map_err(|_| "server.owner_unavailable")?;
    if !server_owner_channel_scope_matches(
        &owner,
        server_workspace_id,
        &scope.native.owner_person_id,
        &scope.identity_public_key,
        &scope.native.device_id,
        &scope.device_public_key,
    ) {
        return Err("server.owner_authentication_required");
    }
    let governance = postgres
        .governance()
        .map_err(|_| "beichen.framework_owner_binding_not_ready")?;
    let formal = postgres
        .xingshi_formal_if_initialized()
        .map_err(|_| "beichen.framework_owner_binding_not_ready")?;
    identity.check_interconnect_scope(&scope)?;
    let root = governance
        .try_installation_root_binding()
        .map_err(|_| "beichen.framework_owner_binding_unavailable")?
        .ok_or("beichen.framework_owner_binding_not_ready")?;
    if root.workspace_id != scope.profile.workspace_database_key() {
        return Err("beichen.framework_owner_binding_integrity_violation");
    }
    let native = formal
        .try_resolve_runtime_identity(&RuntimeIdentityResolveRequest {
            workspace_id: root.workspace_id.clone(),
            ingress_domain: YICHEN_NATIVE_INGRESS_DOMAIN.to_owned(),
            stable_endpoint: BEICHEN_NATIVE_STABLE_ENDPOINT.to_owned(),
            channel_account_id: scope.native.native_principal_id.clone(),
        })
        .map_err(|_| "beichen.framework_owner_binding_unavailable")?
        .ok_or("beichen.framework_owner_binding_not_ready")?;
    // This existing server operation determines the issued member ID; the
    // local owner ID or display name is never used as a substitute.
    identity.check_interconnect_scope(&scope)?;
    let member = membership
        .ensure_owner_principal(server_workspace_id, now)
        .map_err(|_| "server.owner_principal_unavailable")?;
    let creator = crate::server_runtime_binding::capture_local_server_creator(identity, &scope, membership, server_workspace_id)?
        .filter(|creator| creator.member_ref() == member.member_id)
        .ok_or("beichen.framework_owner_binding_not_ready")?;
    let mut nicknames = vec![scope.native.display_name.clone()];
    if member.display_name != scope.native.display_name {
        nicknames.push(member.display_name.clone());
    }
    for attempt in 0..OWNER_CHANNEL_BIND_RETRY_LIMIT {
        let target = governance
            .try_native_principal_binding_target(&root.workspace_id, &native.person_id)
            .map_err(|error| match error.kind() {
                XingshiFormalErrorKind::NotFound => "beichen.framework_owner_binding_not_ready",
                _ => "beichen.framework_owner_binding_unavailable",
            })?;
        let request = BindVerifiedChannelAccountRequest {
            actor_person_id: native.person_id.clone(),
            target_person_id: native.person_id.clone(),
            workspace_id: root.workspace_id.clone(),
            ingress_domain: "external_channel".to_owned(),
            stable_endpoint: format!("yichen_framework:{server_workspace_id}"),
            account_id: creator.business_account_id().to_owned(),
            nicknames: nicknames.clone(),
            attributes: BTreeMap::new(),
            expected_relationship_revision: target.relationship_revision,
            expected_governance_revision: target.governance_revision,
        };
        identity.check_interconnect_scope(&scope)?;
        match governance.bind_verified_channel_account(&request) {
            Ok(_) => {
                identity.check_interconnect_scope(&scope)?;
                return Ok(());
            }
            Err(error)
                if error.kind() == XingshiFormalErrorKind::Conflict
                    && attempt + 1 < OWNER_CHANNEL_BIND_RETRY_LIMIT => {}
            Err(error) if error.kind() == XingshiFormalErrorKind::Conflict => {
                return Err("beichen.framework_owner_binding_conflict");
            }
            Err(_) => return Err("beichen.framework_owner_binding_unavailable"),
        }
    }
    Err("beichen.framework_owner_binding_conflict")
}

pub(crate) fn sidecar(
    beichen: &DesktopBeichenState,
    owner_id: &str,
    operation: &str,
    payload: Value,
) -> Result<Value, &'static str> {
    beichen
        .framework_operation(owner_id, operation, payload, &ipc::fresh_trace()?)
        .map_err(|error| {
            crate::interconnect_debug::record(
                match operation {
                    "framework.message.submit" => "framework.sidecar_submit",
                    "framework.responses.claim" => "framework.sidecar_claim",
                    "framework.responses.settle" => "framework.sidecar_settle",
                    _ => "framework.sidecar",
                },
                Some(&error.code),
                0,
                None,
                None,
            );
            public_framework_failure_code(&error.code)
        })
}

fn submit_native_server_creator(
    app: &AppHandle,
    identity: &DesktopIdentityState,
    scope: &crate::auth::AuthenticatedInterconnectScope,
    beichen: &DesktopBeichenState,
    creator: &crate::server_runtime_binding::VerifiedLocalServerCreator,
    license: &yichen_contracts::ServerLicense,
    payload: Value,
    native_content:Option<Value>,
) -> Result<Value, &'static str> {
    let current_app = app.clone();
    let captured_scope = scope.clone();
    let captured_creator = creator.clone();
    let captured_license = license.clone();
    let read_current: crate::beichen::NativeServerCurrentRead = Arc::new(move || {
        let identity = current_app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(&captured_scope)?;
        let postgres = current_app.state::<DesktopPostgresState>();
        if postgres.primary_server_public_license()? != captured_license {
            return Err("server.owner_authentication_required");
        }
        let client = postgres.try_connect_primary_server_database_if_running_with_license(&identity, &captured_license)?
            .ok_or("server.owner_unavailable")?;
        let membership = PostgresMembershipStore::new(client);
        let current = crate::server_runtime_binding::capture_local_server_creator(
            &identity, &captured_scope, &membership, &captured_license.claims.workspace_id)?;
        if current.as_ref() != Some(&captured_creator) {
            return Err("server.owner_authentication_required");
        }
        identity.check_interconnect_scope(&captured_scope)
    });
    let commit_app = app.clone();
    let commit_scope = scope.clone();
    let commit_current: crate::beichen::NativeServerCommitFence = Arc::new(move |commit| {
        let identity = commit_app.state::<DesktopIdentityState>();
        let _native = identity.enter_interconnect_commit(&commit_scope)?;
        commit()
    });
    beichen.framework_native_server_message(identity, scope, creator.clone(), payload,native_content,
        read_current, commit_current, &ipc::fresh_trace()?)
        .map_err(|error| {
            crate::interconnect_debug::record("framework.server_native", Some(&error.code), 0, None, None);
            public_framework_failure_code(&error.code)
        })
}

fn process_server_ingress(
    workspace_id: &str,
    ingress: yichen_server::FrameworkConversationIngress,
    creator: Option<&crate::server_runtime_binding::VerifiedLocalServerCreator>,
    mut check_scope: impl FnMut() -> Result<(), &'static str>,
    mut submit: impl FnMut(
        Option<&crate::server_runtime_binding::VerifiedLocalServerCreator>,
        Value,
    ) -> Result<Value, &'static str>,
    mut publish_refusal: impl FnMut(&yichen_contracts::ServerConversationMessage) -> Result<(), &'static str>,
    mut acknowledge: impl FnMut(u64) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let creator = creator.filter(|creator| {
        ingress.local_owner
            && creator.member_ref() == ingress.message.author_member_id
            && ingress.author_kind == yichen_contracts::ServerConversationIngressAuthorKind::User
    });
    let message = ingress.message;
    check_scope()?;
    if ingress.local_owner && creator.is_none() {
        // Preserve the shared watermark rule: refuse visibly before acknowledging.
        publish_refusal(&message)?;
        check_scope()?;
        return acknowledge(message.workspace_event_sequence);
    }
    let payload = json!({
        "workspace_id": workspace_id, "transport": "server",
        "account_id": creator.map_or(message.author_member_id.as_str(), |creator| creator.formal_person_account_id()),
        "account_name": message.author_display_name, "actor_kind": ingress.author_kind,
        "channel_role_id": message.author_role_id, "channel_role_label": message.author_role_label,
        "channel_role_kind": message.author_role_kind, "conversation_id": message.thread_id,
        "conversation_kind": if ingress.group { "group" } else { "direct" },
        "message_id": message.message_id, "text": message.body_text, "timestamp_ms": message.created_at_unix_ms,
    });
    let accepted = submit(creator, payload)?;
    if accepted.get("accepted").and_then(Value::as_bool) != Some(true) {
        return Err("beichen.framework_ingress_rejected");
    }
    check_scope()?;
    acknowledge(message.workspace_event_sequence)
}

pub(crate) fn server_operation(
    app: AppHandle,
) -> crate::remote_capability_adapter::FrameworkOperation {
    Arc::new(move |operation, mut payload| {
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        let postgres = app.state::<DesktopPostgresState>();
        let license = postgres.primary_server_public_license()?;
        if payload.get("workspace_id").and_then(Value::as_str)
            != Some(license.claims.workspace_id.as_str())
        {
            return Err("remote.capability_workspace_mismatch");
        }
        if matches!(
            operation,
            "framework.live_barrier" | "framework.activity_snapshot"
        ) {
            let object = payload
                .as_object_mut()
                .ok_or("remote.capability_arguments_invalid")?;
            object.remove("workspace_id");
            if !object.is_empty() {
                return Err("remote.capability_arguments_invalid");
            }
        }
        identity.check_interconnect_scope(&scope)?;
        let result = sidecar(
            &app.state::<DesktopBeichenState>(),
            &scope.native.owner_person_id,
            operation,
            payload,
        );
        identity.check_interconnect_scope(&scope)?;
        result
    })
}

fn public_framework_failure_code(code: &str) -> &'static str {
    if let Some(code) = framework_session_failure_code(code) {
        return code;
    }
    match code {
        "beichen.operation_busy" => "beichen.operation_busy",
        "beichen.background_request_busy" => "beichen.background_request_busy",
        "beichen.not_running" => "beichen.not_running",
        "beichen.not_ready" => "beichen.not_ready",
        "beichen.request_timed_out" => "beichen.request_timed_out",
        "beichen.ordinary_request_slots_exhausted" => "beichen.ordinary_request_slots_exhausted",
        "beichen.protocol_timed_out" => "beichen.protocol_timed_out",
        "beichen.protocol_disconnected" => "beichen.protocol_disconnected",
        "beichen.request_owner_mismatch" => "beichen.request_owner_mismatch",
        "beichen.request_cancelled" => "beichen.request_cancelled",
        "beichen.state_unavailable" => "beichen.state_unavailable",
        "beichen.conversation_history_busy" => "beichen.conversation_history_busy",
        "beichen.connector_ingress_authority_scope_mismatch" => "beichen.framework_ingress_rejected",
        "framework.response_claim_busy" => "framework.response_claim_busy",
        "framework.run_scope_invalid" => "framework.run_scope_invalid",
        "framework.run_handle_stale" => "framework.run_handle_stale",
        "framework.interaction_stale" => "framework.interaction_stale",
        "framework.interaction_response_invalid" => "framework.interaction_response_invalid",
        "framework.interaction_forbidden" => "framework.interaction_forbidden",
        "framework.mutation_conflict" => "framework.mutation_conflict",
        _ => "beichen.framework_operation_failed",
    }
}

pub(crate) fn framework_session_failure_code(code: &str) -> Option<&'static str> {
    const CODES: &[&str] = &[
        "framework.session_invalid", "framework.session_denied", "framework.session_not_found",
        "framework.session_closed", "framework.session_mutation_conflict", "framework.session_revision_conflict",
        "framework.session_admission_failed",
        "beichen.conversation_session_busy", "beichen.conversation_session_source_unavailable",
        "beichen.conversation_session_result_unknown",
    ];
    CODES.iter().copied().find(|candidate| *candidate == code)
}

fn valid_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn valid_framework_session_id(value: &str) -> bool {
    valid_lower_hex(value, 32)
}

fn framework_session_id(value: &str) -> Result<&str, &'static str> {
    valid_framework_session_id(value).then_some(value).ok_or("framework.session_invalid")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileArguments {
    #[serde(default)]
    known_revision: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryArguments {
    conversation_id: String,
    #[serde(default)]
    cursor: Option<u64>,
    #[serde(default)]
    run_cursor: Option<u64>,
    #[serde(default)]
    run_request_ids: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendArguments {
    conversation_id: String,
    mutation_id: String,
    text: String,
}

pub(crate) fn is_framework_mutation(action: &str) -> bool {
    matches!(
        action,
        "framework.send"
            | "framework.respond"
            | "framework.cancel"
            | "framework.session_create"
            | "framework.session_rename"
            | "framework.session_close"
            | "conversation.framework_respond"
            | "conversation.framework_cancel"
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunMutationArguments {
    mutation_id: String,
    run_id: String,
    run_handle: String,
    #[serde(default)]
    interaction_id: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    decision: Option<String>,
}

pub(crate) fn run_mutation_payload(
    workspace_id: &str,
    account_id: &str,
    conversation_id: &str,
    transport: &str,
    action: &str,
    arguments: Value,
    idempotency_key: Option<&str>,
) -> Result<(&'static str, Value), &'static str> {
    let args: RunMutationArguments = serde_json::from_value(arguments.clone())
        .map_err(|_| "remote.capability_arguments_invalid")?;
    if args.run_id.is_empty() || args.run_handle.is_empty() {
        return Err("remote.capability_arguments_invalid");
    }
    if idempotency_key != Some(args.mutation_id.as_str()) {
        return Err("remote.idempotency_binding_invalid");
    }
    let respond = matches!(
        action,
        "framework.respond" | "conversation.framework_respond"
    );
    if respond {
        let valid_input =
            args.kind.as_deref() == Some("input") && args.text.is_some() && args.decision.is_none();
        let valid_confirmation = args.kind.as_deref() == Some("confirmation")
            && args.text.is_none()
            && matches!(args.decision.as_deref(), Some("approve" | "reject"));
        if args.interaction_id.is_none() || !(valid_input || valid_confirmation) {
            return Err("remote.capability_arguments_invalid");
        }
        if let Some(text) = &args.text {
            validate_text(text)?;
        }
    } else if args.interaction_id.is_some()
        || args.kind.is_some()
        || args.text.is_some()
        || args.decision.is_some()
    {
        return Err("remote.capability_arguments_invalid");
    }
    let mut payload = arguments;
    let fields = payload
        .as_object_mut()
        .ok_or("remote.capability_arguments_invalid")?;
    for (key, value) in [
        ("workspace_id", workspace_id),
        ("account_id", account_id),
        ("conversation_id", conversation_id),
        ("transport", transport),
    ] {
        fields.insert(key.to_owned(), json!(value));
    }
    Ok((
        if respond {
            "framework.interaction.respond"
        } else {
            "framework.run.cancel"
        },
        payload,
    ))
}

fn validate_text(text: &str) -> Result<(), &'static str> {
    if text.trim().is_empty()
        || text.chars().count() > SERVER_CONVERSATION_MAX_BODY_CHARS
        || text.len() > SERVER_CONVERSATION_MAX_BODY_BYTES
    {
        return Err("remote.capability_arguments_invalid");
    }
    Ok(())
}

pub(crate) fn public_profile(
    beichen: &DesktopBeichenState,
    owner_id: &str,
    enabled: bool,
    arguments: Value,
    member_id: Option<&str>,
) -> Result<Value, &'static str> {
    let arguments: ProfileArguments =
        serde_json::from_value(arguments).map_err(|_| "remote.capability_arguments_invalid")?;
    if !enabled {
        return Ok(json!({"enabled": false}));
    }
    let mut profile = sidecar(
        beichen,
        owner_id,
        "framework.profile.read",
        json!({
            "known_revision": arguments.known_revision,
        }),
    )?;
    let fields = profile
        .as_object_mut()
        .ok_or("beichen.framework_profile_invalid")?;
    fields.insert("enabled".into(), Value::Bool(true));
    fields.insert(
        "member_id".into(),
        member_id.map_or(Value::Null, |id| Value::String(id.into())),
    );
    Ok(profile)
}

fn validate_framework_session_ref(session: &ConversationSessionRefV1, workspace: &str) -> Result<(), &'static str> {
    if session.authority != ConversationSessionAuthorityV1::Framework || session.source_workspace_id != workspace {
        return Err("framework.session_denied");
    }
    session.validate().map_err(|_| "framework.session_invalid")?;
    framework_session_id(&session.conversation_id).map(|_| ())
}

fn framework_session_directory(
    beichen: &DesktopBeichenState,
    owner_id: &str,
    account_id: &str,
    enabled: bool,
    invocation: &WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<Value, &'static str> {
    const INVALID: &str = "framework.session_invalid";
    let arguments = invocation.arguments.clone();
    let workspace = &invocation.workspace_id;
    let (operation, mutation, selected) = match invocation.action.as_str() {
        "framework.session_list" => {
            serde_json::from_value::<ConversationSessionListRequestV1>(arguments.clone()).map_err(|_| INVALID)?;
            ("framework.session.list", None, None)
        }
        "framework.session_create" => {
            let args: ConversationSessionCreateRequestV1 = serde_json::from_value(arguments.clone()).map_err(|_| INVALID)?;
            args.validate().map_err(|_| INVALID)?;
            if args.target != ConversationSessionTargetV1::Beichen { return Err(INVALID); }
            ("framework.session.create", Some(args.mutation_id), None)
        }
        "framework.session_rename" => {
            let args: ConversationSessionRenameRequestV1 = serde_json::from_value(arguments.clone()).map_err(|_| INVALID)?;
            args.validate().map_err(|_| INVALID)?;
            validate_framework_session_ref(&args.session, workspace)?;
            ("framework.session.rename", Some(args.mutation_id), Some(args.session))
        }
        "framework.session_close" => {
            let args: ConversationSessionCloseRequestV1 = serde_json::from_value(arguments.clone()).map_err(|_| INVALID)?;
            args.validate().map_err(|_| INVALID)?;
            validate_framework_session_ref(&args.session, workspace)?;
            ("framework.session.close", Some(args.mutation_id), Some(args.session))
        }
        _ => return Err("remote.capability_operation_unsupported"),
    };
    if invocation.idempotency_key.as_deref() != mutation.as_deref() {
        return Err("remote.idempotency_binding_invalid");
    }
    if mutation.is_some() && !enabled {
        return Err("remote.capability_disabled");
    }
    let value = sidecar(beichen, owner_id, operation,
        json!({"workspace_id":workspace, "account_id":account_id, "request":arguments}))?;
    if let Some(mutation_id) = mutation {
        let receipt: ConversationSessionMutationReceiptV1 = serde_json::from_value(value.clone())
            .map_err(|_| "remote.capability_response_invalid")?;
        if receipt.mutation_id != mutation_id || selected.is_some_and(|expected| expected != receipt.session.session)
            || receipt.session.target != ConversationSessionTargetV1::Beichen {
            return Err("remote.capability_response_invalid");
        }
        validate_framework_session_ref(&receipt.session.session, workspace)?;
    } else {
        let page: ConversationSessionPageV1 = serde_json::from_value(value.clone())
            .map_err(|_| "remote.capability_response_invalid")?;
        if page.sessions.len() > 30 { return Err("remote.capability_response_invalid"); }
        for summary in &page.sessions {
            validate_framework_session_ref(&summary.session, workspace)?;
            if summary.target != ConversationSessionTargetV1::Beichen { return Err("remote.capability_response_invalid"); }
        }
    }
    Ok(value)
}

pub(crate) fn invoke_personal(
    beichen: &DesktopBeichenState,
    owner_id: &str,
    account_id: &str,
    authenticated_person_id: &str,
    account_name: &str,
    enabled: bool,
    invocation: &WorkspaceRemoteCapabilityInvokeRequest,
    now: u64,
) -> Result<WorkspaceRemoteCapabilityInvokeResult, &'static str> {
    invocation
        .validate()
        .map_err(|_| "remote.capability_request_invalid")?;
    if invocation.content_id != "framework.beichen" {
        return Err("remote.capability_operation_unsupported");
    }
    let expected_effect = if is_framework_mutation(&invocation.action) {
        RemoteRequestEffect::Mutation
    } else {
        RemoteRequestEffect::ReadOnly
    };
    if invocation.effect != expected_effect {
        return Err("remote.capability_effect_mismatch");
    }
    let data = match invocation.action.as_str() {
        "framework.profile" => public_profile(
            beichen,
            owner_id,
            enabled,
            invocation.arguments.clone(),
            None,
        )?,
        "framework.session_list" | "framework.session_create" | "framework.session_rename" | "framework.session_close" =>
            framework_session_directory(beichen, owner_id, account_id, enabled, invocation)?,
        "framework.live_poll" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct LiveArguments {
                conversation_id: String,
                epoch: String,
            }
            let args: LiveArguments = serde_json::from_value(invocation.arguments.clone())
                .map_err(|_| "remote.capability_arguments_invalid")?;
            let conversation = framework_session_id(&args.conversation_id)?;
            let mut result = sidecar(
                beichen,
                owner_id,
                "framework.live_poll",
                json!({
                    "workspace_id": invocation.workspace_id, "account_id": account_id,
                    "conversation_id": conversation, "epoch": args.epoch,
                }),
            )?;
            if let Some(event) = result.get("event").filter(|event| !event.is_null()) {
                if event.get("workspace_id").and_then(Value::as_str) != Some(invocation.workspace_id.as_str())
                    || event.get("conversation_id").and_then(Value::as_str) != Some(conversation)
                    || (event.get("role").and_then(Value::as_str) == Some("user")
                        && event.get("author_id").and_then(Value::as_str) != Some(account_id))
                {
                    return Err("beichen.live_response_invalid");
                }
            }
            let object = result
                .as_object_mut()
                .ok_or("beichen.live_response_invalid")?;
            object.insert("caller_account_id".to_owned(), json!(account_id));
            object.insert(
                "caller_person_id".to_owned(),
                json!(authenticated_person_id),
            );
            object.insert(
                "activity".to_owned(),
                sidecar(beichen, owner_id, "framework.activity_snapshot", json!({}))
                    .unwrap_or(serde_json::Value::Null),
            );
            result
        }
        "framework.messages" | "framework.content_messages_v1" => {
            let args: HistoryArguments = serde_json::from_value(invocation.arguments.clone())
                .map_err(|_| "remote.capability_arguments_invalid")?;
            let conversation = framework_session_id(&args.conversation_id)?;
            sidecar(
                beichen,
                owner_id,
                if invocation.action=="framework.content_messages_v1" {"framework.content_history"}else{"framework.history.messages"},
                json!({
                    "workspace_id": invocation.workspace_id, "account_id": account_id,
                    "conversation_id": conversation, "cursor": args.cursor,
                    "run_cursor": args.run_cursor, "run_request_ids": args.run_request_ids,
                }),
            )?
        }
        "framework.send" => {
            if !enabled {
                return Err("remote.capability_disabled");
            }
            let args: SendArguments = serde_json::from_value(invocation.arguments.clone())
                .map_err(|_| "remote.capability_arguments_invalid")?;
            let conversation = framework_session_id(&args.conversation_id)?;
            if args.mutation_id.len() != 32
                || !args
                    .mutation_id
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
                || invocation.idempotency_key.as_deref() != Some(&args.mutation_id)
                || args.text.trim().is_empty()
                || args.text.len() > SERVER_CONVERSATION_MAX_BODY_BYTES
                || args.text.chars().count() > SERVER_CONVERSATION_MAX_BODY_CHARS
            {
                return Err("remote.capability_arguments_invalid");
            }
            let submitted = sidecar(
                beichen,
                owner_id,
                "framework.message.submit",
                json!({
                    "workspace_id": invocation.workspace_id, "transport": "personal",
                    "account_id": account_id, "account_name": account_name,
                    "conversation_id": conversation, "conversation_kind": "direct",
                    "message_id": format!("{}:{account_id}:{}", invocation.workspace_id, args.mutation_id),
                    "text": args.text, "timestamp_ms": now,
                }),
            )?;
            if submitted.get("accepted").and_then(Value::as_bool) != Some(true) {
                return Err("beichen.framework_ingress_rejected");
            }
            submitted
        }
        "framework.respond" | "framework.cancel" => {
            let mut arguments = invocation.arguments.clone();
            let conversation = arguments.as_object_mut()
                .and_then(|arguments| arguments.remove("conversation_id"))
                .and_then(|id| id.as_str().map(str::to_owned))
                .ok_or("framework.session_invalid")?;
            let (operation, payload) = run_mutation_payload(
                &invocation.workspace_id,
                account_id,
                framework_session_id(&conversation)?,
                "personal",
                &invocation.action,
                arguments,
                invocation.idempotency_key.as_deref(),
            )?;
            sidecar(beichen, owner_id, operation, payload)?
        }
        _ => return Err("remote.capability_operation_unsupported"),
    };
    let result = WorkspaceRemoteCapabilityInvokeResult {
        content_id: invocation.content_id.clone(),
        action: invocation.action.clone(),
        data,
    };
    result
        .validate()
        .map_err(|_| "remote.capability_response_invalid")?;
    Ok(result)
}

impl FrameworkPump {
    fn refresh_owner_scope(&mut self, owner_id: &str, epoch: &str) {
        if self.owner_id.as_deref() != Some(owner_id) || self.owner_epoch.as_deref() != Some(epoch)
        {
            self.owner_id = Some(owner_id.to_owned());
            self.owner_epoch = Some(epoch.to_owned());
            self.profile = None;
            self.personal_rejections = IngressCooldown::default();
            self.server_rejections = IngressCooldown::default();
            self.personal_pdi_reproof_cursor = None;
            self.received_cache_cursor=None;
            self.chart_source_cursor=None;
            self.received_cache_after=0;
        }
    }

    /// Runs in the existing host maintenance loop. Never starts Postgres or
    /// connects to a peer, and advances ingress only after runtime acceptance.
    pub(crate) fn tick(
        &mut self,
        app: &AppHandle,
        identity: &DesktopIdentityState,
        beichen: &DesktopBeichenState,
        postgres: &DesktopPostgresState,
        now: u64,
    ) -> Result<(), &'static str> {
        let Some(scope) = identity.authenticated_interconnect_scope()? else {
            return Ok(());
        };
        match beichen.ensure_person_ready(&scope.native.owner_person_id) {
            Ok(()) => {}
            Err("beichen.not_ready" | "beichen.identity_not_bound") => return Ok(()),
            Err(code) => return Err(code),
        }
        let owner_id = scope.native.owner_person_id.clone();
        let device_id = scope.native.device_id.clone();
        self.refresh_owner_scope(&owner_id, &scope.epoch);
        if now>=self.received_cache_after {
            self.received_cache_after=now.saturating_add(30_000);
            match crate::interconnect_runtime::conversation_media_native::maintain_received_media_cache(app,&scope,beichen,self.received_cache_cursor.as_deref(),now) {
                Ok(cursor)=>self.received_cache_cursor=cursor,
                Err(code)=>crate::interconnect_debug::record("framework.received_cache_held",Some(code),0,None,None),
            }
            // This owner also covers design sessions that produced no image.
            let maintained = identity.check_interconnect_scope(&scope).and_then(|()| {
                sidecar(beichen, &owner_id, "framework.data_chart.maintain", json!({"cursor":self.chart_source_cursor.as_deref()}))
            }).and_then(|value| {
                identity.check_interconnect_scope(&scope)?;
                chart_maintenance_cursor(value)
            });
            match maintained {
                Ok(cursor)=>self.chart_source_cursor=cursor,
                Err(code)=>crate::interconnect_debug::record("framework.chart_source_held",Some(code),0,None,None),
            }
        }
        // Personal delivery publishes into its scoped history on the sidecar.
        // It must finish accepted output even when the listener or toggle is off.
        identity.check_interconnect_scope(&scope)?;
        let personal_claim = sidecar(
            beichen,
            &owner_id,
            "framework.responses.claim",
            json!({
                "workspace_id": scope.profile.personal_workspace_id(), "limit": 32,
            }),
        );
        if let Ok(claimed)=personal_claim {
            settle_local_personal_media(app,identity,beichen,&scope,claimed,now)?;
        }
        let personal_result = pdi::tick(app, identity, beichen, postgres, &scope, &mut self.profile,
            &mut self.personal_pdi_reproof_cursor, &mut self.personal_rejections, now);
        identity.check_interconnect_scope(&scope)?;
        let inspection = DesktopServerRuntimeMaterial::inspect_root_read_only(
            &postgres.primary_server_root(),
            now,
        )?;
        if inspection.condition != DesktopServerRootCondition::Ready {
            return personal_result;
        }
        let license = inspection
            .public_material
            .ok_or("server.runtime_material_invalid")?
            .license;
        let Some(client) = postgres
            .try_connect_primary_server_database_if_running_with_license(identity, &license)?
        else {
            return personal_result;
        };
        let membership = PostgresMembershipStore::new(client);
        let owner = membership
            .owner(&license.claims.workspace_id)
            .map_err(|_| "server.owner_unavailable")?;
        if owner.person_id != owner_id || owner.device_id != device_id {
            return Err("server.owner_authentication_required");
        }
        let creator = crate::server_runtime_binding::capture_local_server_creator(identity, &scope, &membership, &license.claims.workspace_id)?;
        let store = PostgresConversationStore::new(
            membership
                .into_client()
                .map_err(|_| "server.owner_unavailable")?,
        );
        let workspace_id = &license.claims.workspace_id;
        if !store
            .framework_is_configured(workspace_id)
            .map_err(|_| "beichen.framework_store_unavailable")?
        {
            return personal_result;
        }
        identity.check_interconnect_scope(&scope)?;
        let projection = sidecar(
            beichen,
            &owner_id,
            "framework.profile.read",
            json!({
                "known_revision": self.profile.as_ref().map(|profile| &profile.revision),
            }),
        )?;
        identity.check_interconnect_scope(&scope)?;
        if projection.get("not_modified").and_then(Value::as_bool) != Some(true) {
            self.profile = Some(
                serde_json::from_value(projection)
                    .map_err(|_| "beichen.framework_profile_invalid")?,
            );
        }
        let profile = self
            .profile
            .as_ref()
            .ok_or("beichen.framework_profile_invalid")?;
        let member = store
            .synchronize_framework_actor(
                workspace_id,
                &profile.display_name,
                profile.avatar_data_url.as_deref(),
                now,
            )
            .map_err(|_| "beichen.framework_store_unavailable")?;
        let ingress_result = (|| -> Result<(), &'static str> {
            if member.enabled {
                for ingress in store
                    .framework_ingress_batch(workspace_id)
                    .map_err(|_| "beichen.framework_store_unavailable")?
                {
                    // Server ACKs advance a shared watermark: never skip ahead.
                    let id = ingress.message.message_id.clone();
                    if !self.server_rejections.submit(workspace_id, &id, std::time::Instant::now(), || process_server_ingress(
                        workspace_id,
                        ingress,
                        creator.as_ref(),
                        || identity.check_interconnect_scope(&scope),
                        |creator, mut payload| {
                            let native_content=content_media::server(app,&scope,&store,workspace_id,&payload)?;
                            let accepted=if let Some(creator) = creator {
                                payload["origin"] = creator.origin_v2(identity, &scope)?;
                                submit_native_server_creator(app, identity, &scope, beichen, creator, &license, payload,native_content.clone())
                            } else {
                                let payload=if let Some(content)=native_content.as_ref() {json!({"message":payload,"native_content":content})}else{payload};
                                sidecar(beichen, &owner_id, "framework.message.submit", payload)
                            }?;
                            crate::interconnect_runtime::conversation_media_native::bind_received_bundle_run(app,&scope,native_content.as_ref(),&accepted)?;
                            Ok(accepted)
                        },
                        |message| store.publish_framework_reply_with_live_body(
                            workspace_id,
                            &message.thread_id,
                            &format!("owner-binding-pending:{}", message.message_id),
                            "系统提示：本机渠道身份尚未就绪，请稍后重试（beichen.framework_owner_binding_not_ready）",
                            now,
                            false,
                        ).map(|_| ()).map_err(|_| "beichen.framework_store_unavailable"),
                        |sequence| store.acknowledge_framework_ingress(workspace_id, sequence)
                            .map_err(|_| "beichen.framework_store_unavailable"),
                    ))? {
                        break;
                    }
                }
            }
            Ok(())
        })();
        identity.check_interconnect_scope(&scope)?;
        let claimed = sidecar(
            beichen,
            &owner_id,
            "framework.responses.claim",
            json!({"workspace_id": workspace_id, "limit": 32}),
        )?;
        identity.check_interconnect_scope(&scope)?;
        let deliveries: Vec<FrameworkDelivery> = serde_json::from_value(
            claimed
                .get("deliveries")
                .cloned()
                .ok_or("beichen.framework_response_invalid")?,
        )
        .map_err(|_| "beichen.framework_response_invalid")?;
        for delivery in deliveries {
            identity.check_interconnect_scope(&scope)?;
            let segments = if delivery.segments.is_empty() {
                vec![FrameworkDeliverySegment {
                    publication_id: delivery.response_id.clone(),
                    ordinal: 0,
                    text: delivery.text,
                    content: None,
                    media_sources: Vec::new(),
                }]
            } else {
                delivery.segments
            };
            let mut receipts = Vec::new();
            let mut status = "delivered";
            let mut error_code = None;
            for segment in segments {
                identity.check_interconnect_scope(&scope)?;
                let published=if let Some(content)=&segment.content {
                    crate::interconnect_runtime::conversation_media_native::prepare_framework_content_media(app,&scope,workspace_id,
                        &delivery.conversation_id,&segment.publication_id,content,&segment.media_sources,now)
                        .and_then(|()|store.publish_framework_content_with_live_body(workspace_id,&delivery.conversation_id,
                            &segment.publication_id,content,now,delivery.live_body).map_err(framework_publication_failure))
                }else if !segment.media_sources.is_empty(){Err(("beichen.framework_response_invalid",false))}else{store.publish_framework_reply_with_live_body(
                    workspace_id,
                    &delivery.conversation_id,
                    &segment.publication_id,
                    &segment.text,
                    now,
                    delivery.live_body,
                ).map_err(framework_publication_failure)};
                match published {
                    Ok(message_id) => {
                        if let Some(content)=&segment.content {
                            let key=crate::interconnect_runtime::conversation_media_native::ai_content_source_key(workspace_id,&delivery.conversation_id,
                                &yichen_contracts::ConversationMediaPublicationV1::NativeReply {response_id:segment.publication_id.clone()})?;
                            crate::interconnect_runtime::conversation_media_native::complete_ai_content_publication(app,&scope,content,&key,now);
                        }
                        receipts.push(
                        json!({"ordinal": segment.ordinal, "platform_message_id": message_id}),
                    )},
                    Err((code,uncertain)) => {
                        (status,error_code)=(if uncertain{"publication_uncertain"}else{"failed"},Some(code));
                        break;
                    }
                }
            }
            identity.check_interconnect_scope(&scope)?;
            sidecar(
                beichen,
                &owner_id,
                "framework.responses.settle",
                json!({
                    "response_id": delivery.response_id, "lease_token": delivery.lease_token,
                    "status": status, "error_code": error_code,
                    "segments": receipts,
                }),
            )?;
        }
        ingress_result.and(personal_result)
    }
}

fn framework_publication_failure(error:yichen_server::ServerConversationError)->(&'static str,bool){
    if matches!(error.kind(),ServerConversationErrorKind::AccessDenied|ServerConversationErrorKind::NotFound|ServerConversationErrorKind::InvalidInput|ServerConversationErrorKind::IdempotencyConflict){
        ("beichen.framework_publish_rejected",false)
    }else{("beichen.framework_publish_failed",true)}
}

#[cfg(test)]
#[test]
fn rejected_capture_does_not_spin_overtake_or_delay_unrelated_acks() {
    let mut guard = IngressCooldown::default();
    let events = [("first", "a"), ("first", "b"), ("second", "c")];
    let mut observed = Vec::new();
    let reject = public_framework_failure_code("beichen.connector_ingress_authority_scope_mismatch");
    for expected in [Err("beichen.framework_ingress_rejected"), Ok(())] {
        let result = guard.personal_batch("host", &events, |&(thread, id)| (thread, id), |&(_, id)| {
            observed.push(id);
            if id == "a" { Err(reject) } else { Ok(()) }
        });
        assert_eq!(result, expected);
    }
    assert_eq!(observed, ["a", "c", "c"]);
    let now = std::time::Instant::now();
    assert_eq!(guard.submit("other", "a", now, || Ok(())), Ok(true));
    assert_eq!(guard.submit("host", "a", now, || panic!("too soon")), Ok(false));
    assert_eq!(guard.submit("host", "b", now, || Err("beichen.operation_busy")), Err("beichen.operation_busy"));
    assert_eq!(guard.submit("host", "b", now, || Ok(())), Ok(true));
    assert_eq!(guard.submit("host", "a", now + std::time::Duration::from_secs(30), || Ok(())), Ok(true));
}

#[cfg(test)]
mod tests {
    #[test]
    fn exposes_only_the_known_response_claim_busy_code() {
        assert_eq!(
            super::public_framework_failure_code("framework.response_claim_busy"),
            "framework.response_claim_busy"
        );
        assert_eq!(
            super::public_framework_failure_code("framework.response_claim_busy.unknown"),
            "beichen.framework_operation_failed"
        );
    }

    #[test]
    fn generated_chart_maintenance_accepts_only_the_separate_bounded_scope_cursor() {
        let good=serde_json::json!({"version":1,"cursor":"a".repeat(64),"examined":8,"removed":12,"protected":1});
        assert_eq!(super::chart_maintenance_cursor(good.clone()).unwrap(),Some("a".repeat(64)));
        for (field,value) in [("cursor",serde_json::json!(format!("att_{}","b".repeat(32)))),
            ("examined",serde_json::json!(9)),("removed",serde_json::json!(-1)),("protected",serde_json::json!(9)),
            ("version",serde_json::json!(2))] {
            let mut wrong=good.clone();wrong[field]=value;
            assert!(super::chart_maintenance_cursor(wrong).is_err(),"{field}");
        }
        let mut pump=super::FrameworkPump::default();pump.chart_source_cursor=Some("a".repeat(64));
        pump.refresh_owner_scope("new-person","new-epoch");
        assert!(pump.chart_source_cursor.is_none());
    }

    #[test]
    fn framework_delivery_missing_live_marker_preserves_history_without_a_bubble() {
        let body=serde_json::json!({"response_id":"response","lease_token":"lease","conversation_id":"thread","text":"original history"});
        let legacy:super::FrameworkDelivery=serde_json::from_value(body.clone()).unwrap();
        assert!(!legacy.live_body);
        assert_eq!(legacy.text,"original history");
        let mut current=body;current["live_body"]=serde_json::json!(true);
        assert!(serde_json::from_value::<super::FrameworkDelivery>(current).unwrap().live_body);
    }
    use super::*;

    fn server_ingress(member_id: &str, local_owner: bool) -> yichen_server::FrameworkConversationIngress {
        yichen_server::FrameworkConversationIngress {
            message: yichen_contracts::ServerConversationMessage {
                message_id: "a".repeat(32), thread_id: "b".repeat(32), author_member_id: member_id.to_owned(),
                author_display_name: "Same owner display name".to_owned(), author_role_id: "member".to_owned(),
                author_role_label: "Member".to_owned(), author_role_kind: yichen_contracts::ServerRoleKind::Member,
                reply_to_message_id: None, body_text: "ordinary account input".to_owned(),
                thread_sequence: 7, workspace_event_sequence: 9, created_at_unix_ms: 100,
            },
            group: true, local_owner, author_kind: yichen_contracts::ServerConversationIngressAuthorKind::User,
        }
    }

    #[test]
    fn server_ingress_ordinary_account_uses_original_member32_without_creator_or_origin() {
        use std::cell::RefCell;
        let creator = crate::server_runtime_binding::VerifiedLocalServerCreator::synthetic_for_authority_test();
        for captured in [None, Some(&creator)] {
            for member_id in ["6".repeat(32), creator.member_ref().to_owned()] {
                let events = RefCell::new(Vec::new());
                process_server_ingress(&"4".repeat(32), server_ingress(&member_id, false), captured,
                    || { events.borrow_mut().push("scope"); Ok(()) },
                    |native, payload| {
                        assert!(native.is_none(), "ordinary ingress cannot borrow captured creator authority");
                        assert_eq!(payload["account_id"], member_id);
                        assert_eq!(payload["account_id"].as_str().unwrap().len(), 32);
                        assert!(payload.get("origin").is_none());
                        assert_eq!(payload["transport"], "server");
                        assert_eq!(payload["actor_kind"], "user");
                        assert_eq!(payload["channel_role_id"], "member");
                        assert_eq!(payload["message_id"], "a".repeat(32));
                        events.borrow_mut().push("ordinary-submit"); Ok(json!({"accepted": true}))
                    },
                    |_| panic!("ordinary account must not receive an owner-binding refusal"),
                    |sequence| { assert_eq!(sequence, 9); events.borrow_mut().push("ack"); Ok(()) },
                ).unwrap();
                assert_eq!(*events.borrow(), ["scope", "ordinary-submit", "scope", "ack"]);
            }
        }
    }

    #[test]
    fn server_ingress_only_exact_verified_user_creator_uses_native_submit() {
        use std::cell::RefCell;
        let creator = crate::server_runtime_binding::VerifiedLocalServerCreator::synthetic_for_authority_test();
        let events = RefCell::new(Vec::new());
        process_server_ingress(&"4".repeat(32), server_ingress(creator.member_ref(), true), Some(&creator),
            || Ok(()),
            |native, payload| {
                assert_eq!(native, Some(&creator));
                assert_eq!(payload["account_id"], creator.formal_person_account_id());
                events.borrow_mut().push("native-submit"); Ok(json!({"accepted": true}))
            },
            |_| panic!("the exact creator is ready"),
            |_| { events.borrow_mut().push("ack"); Ok(()) },
        ).unwrap();
        assert_eq!(*events.borrow(), ["native-submit", "ack"]);
        for (member, kind, captured) in [
            ("6".repeat(32), yichen_contracts::ServerConversationIngressAuthorKind::User, Some(&creator)),
            (creator.member_ref().to_owned(), yichen_contracts::ServerConversationIngressAuthorKind::Bot, Some(&creator)),
            (creator.member_ref().to_owned(), yichen_contracts::ServerConversationIngressAuthorKind::User, None),
        ] {
            let mut ingress = server_ingress(&member, true); ingress.author_kind = kind;
            let events = RefCell::new(Vec::new());
            process_server_ingress(&"4".repeat(32), ingress, captured, || Ok(()),
                |_, _| panic!("unverified local-owner ingress must not fall back to ordinary or native submit"),
                |message| { assert_eq!(message.message_id, "a".repeat(32)); events.borrow_mut().push("visible-refusal"); Ok(()) },
                |_| { events.borrow_mut().push("ack"); Ok(()) },
            ).unwrap();
            assert_eq!(*events.borrow(), ["visible-refusal", "ack"]);
        }
    }

    #[test]
    fn server_ingress_rejection_unknown_and_scope_drift_never_acknowledge_before_acceptance() {
        use std::cell::Cell;
        for outcome in [Ok(json!({"accepted": false})), Ok(json!({})), Err("beichen.request_timed_out")] {
            let result = process_server_ingress(&"4".repeat(32), server_ingress(&"6".repeat(32), false), None,
                || Ok(()), |_, _| outcome.clone(), |_| panic!("ordinary ingress"), |_| panic!("unaccepted input cannot advance the watermark"));
            assert!(result.is_err());
        }
        let checks = Cell::new(0);
        assert_eq!(process_server_ingress(&"4".repeat(32), server_ingress(&"6".repeat(32), false), None,
            || { checks.set(checks.get() + 1); if checks.get() == 1 { Ok(()) } else { Err("identity.scope_changed") } },
            |_, _| Ok(json!({"accepted": true})), |_| panic!("ordinary ingress"), |_| panic!("changed scope cannot acknowledge")),
            Err("identity.scope_changed"));
        assert_eq!(process_server_ingress(&"4".repeat(32), server_ingress(&"6".repeat(32), true), None,
            || Ok(()), |_, _| panic!("unverified creator"), |_| Err("beichen.framework_store_unavailable"),
            |_| panic!("failed refusal cannot advance the watermark")), Err("beichen.framework_store_unavailable"));
    }

    #[test]
    fn bc01_framework_failures_preserve_only_public_stable_codes() {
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
            "beichen.conversation_history_busy",
            "framework.run_scope_invalid",
            "framework.run_handle_stale",
            "framework.interaction_stale",
            "framework.interaction_response_invalid",
            "framework.interaction_forbidden",
            "framework.mutation_conflict",
        ] {
            assert_eq!(public_framework_failure_code(code), code);
        }
        for private in [
            "unexpected.provider_detail",
            "beichen.request_failed",
            "C:\\private\\identity",
            "https://provider.invalid/?api_key=secret",
        ] {
            assert_eq!(
                public_framework_failure_code(private),
                "beichen.framework_operation_failed"
            );
        }
    }

    #[test]
    fn server_owner_channel_binding_requires_both_formal_identity_and_licensed_device() {
        let owner = ServerOwnerRecord {
            workspace_id: "1".repeat(32),
            person_id: "2".repeat(64),
            identity_public_key: "3".repeat(64),
            device_id: "4".repeat(32),
            device_public_key: "5".repeat(64),
            bound_at_unix_ms: 1,
        };
        let matched = |candidate: &ServerOwnerRecord| {
            server_owner_channel_scope_matches(
                candidate,
                &owner.workspace_id,
                &owner.person_id,
                &owner.identity_public_key,
                &owner.device_id,
                &owner.device_public_key,
            )
        };
        assert!(matched(&owner));
        for changed in [
            ServerOwnerRecord {
                workspace_id: "f".repeat(32),
                ..owner.clone()
            },
            ServerOwnerRecord {
                person_id: "f".repeat(64),
                ..owner.clone()
            },
            ServerOwnerRecord {
                identity_public_key: "f".repeat(64),
                ..owner.clone()
            },
            ServerOwnerRecord {
                device_id: "f".repeat(32),
                ..owner.clone()
            },
            ServerOwnerRecord {
                device_public_key: "f".repeat(64),
                ..owner.clone()
            },
        ] {
            assert!(!matched(&changed));
        }
    }

    #[test]
    fn framework_pump_relogin_invalidates_profile_and_reproof_cache() {
        let mut pump = FrameworkPump::default();
        pump.refresh_owner_scope("owner", "first-login");
        pump.profile = Some(FrameworkPublicProfile {
            display_name: "old profile".to_owned(),
            avatar_data_url: None,
            revision: json!(1),
        });
        pump.personal_pdi_reproof_cursor = Some((
            "original-receiver".to_owned(),
            Some("run_original".to_owned()),
            pdi::WorkbenchFeedbackReproofCursor::default(),
        ));
        pump.refresh_owner_scope("owner", "first-login");
        assert!(pump.profile.is_some());
        assert!(pump.personal_pdi_reproof_cursor.is_some());
        pump.refresh_owner_scope("owner", "second-login");
        assert!(pump.profile.is_none());
        assert!(pump.personal_pdi_reproof_cursor.is_none());
        pump.profile = Some(FrameworkPublicProfile {
            display_name: "second profile".to_owned(),
            avatar_data_url: None,
            revision: json!(2),
        });
        pump.refresh_owner_scope("different-owner", "third-login");
        assert!(pump.profile.is_none());
        assert_eq!(pump.owner_id.as_deref(), Some("different-owner"));
    }

    #[test]
    fn personal_request_arguments_choose_a_session_but_not_an_actor() {
        for extra in [
            "account_id",
            "account_name",
            "workspace_id",
            "timestamp_ms",
            "legacy_account_id",
            "native_principal_id",
            "transport",
        ] {
            let mut args = json!({"mutation_id": "a".repeat(32), "text": "hello", "conversation_id": "b".repeat(32)});
            args[extra] = json!("forged-owner");
            assert!(
                serde_json::from_value::<SendArguments>(args).is_err(),
                "{extra}"
            );
        }
        assert!(
            serde_json::from_value::<HistoryArguments>(json!({
                "cursor": null, "account_id": "someone-else", "conversation_id": "b".repeat(32)
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<HistoryArguments>(json!({
                "cursor": null, "legacy_account_id": "someone-else", "conversation_id": "b".repeat(32)
            }))
            .is_err()
        );
        assert!(serde_json::from_value::<HistoryArguments>(json!({"cursor": 7})).is_err());
        assert!(serde_json::from_value::<HistoryArguments>(json!({"cursor": 7, "conversation_id": "b".repeat(32)})).is_ok());
        assert!(framework_session_id(&"b".repeat(32)).is_ok());
        assert!(framework_session_id(&"b".repeat(64)).is_err());
    }

    #[test]
    fn profile_request_accepts_only_revision_negotiation() {
        assert!(serde_json::from_value::<ProfileArguments>(json!({"known_revision": 4})).is_ok());
        assert!(
            serde_json::from_value::<ProfileArguments>(json!({
                "known_revision": 4, "display_name": "old-name"
            }))
            .is_err()
        );
    }

    #[test]
    fn framework_run_mutations_keep_host_scope_and_explicit_decisions() {
        let request = json!({"mutation_id": "a".repeat(32), "run_id": "run", "run_handle": "handle",
            "interaction_id": "wait", "kind": "confirmation", "decision": "approve"});
        let build = |arguments| {
            run_mutation_payload(
                &"b".repeat(32),
                &"c".repeat(64),
                &"c".repeat(64),
                "personal",
                "framework.respond",
                arguments,
                Some(&"a".repeat(32)),
            )
        };
        let (operation, payload) = build(request.clone()).expect("explicit confirmation");
        assert_eq!(operation, "framework.interaction.respond");
        assert_eq!(payload["account_id"], "c".repeat(64));
        for field in [
            "account_id",
            "workspace_id",
            "conversation_id",
            "transport",
            "owner_id",
        ] {
            let mut forged = request.clone();
            forged[field] = json!("other");
            assert!(build(forged).is_err(), "{field}");
        }
        let mut implicit = request.clone();
        implicit.as_object_mut().unwrap().remove("decision");
        implicit["text"] = json!("approve");
        assert!(build(implicit).is_err());
        assert!(
            run_mutation_payload(
                "workspace",
                "account",
                "conversation",
                "personal",
                "framework.respond",
                request,
                Some("different-mutation")
            )
            .is_err()
        );
        assert!(is_framework_mutation("framework.respond"));
        assert!(is_framework_mutation("framework.cancel"));
        assert!(!is_framework_mutation("framework.messages"));
    }
}
