use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    CONVERSATION_CONTENT_CAPABILITY, CONVERSATION_MEDIA_MAX_BYTES, CONVERSATION_MEDIA_MAX_IMAGES,
    CONVERSATION_MEDIA_MAX_PARTS, CONVERSATION_MEDIA_MIME_TYPES, ConversationContentCapabilitiesV1,
    ConversationContentPartV1, ConversationContentV1, IdempotencyResult, PdiPersonalRosterV1, RemoteRequestEffect,
    WorkspaceRemoteCapabilityInvokeRequest, WorkspaceRemoteCapabilityInvokeResult,
    pdi_relay_canonical_sha256,
};
use yichen_server::{
    PersonalConversationActorKind, PersonalConversationAdmission, PersonalConversationAuthor,
    PersonalConversationContentHistoryV1, PersonalConversationContentPublishV1,
    PersonalConversationContentReceiptV1, PersonalConversationGroupAuthority,
    PersonalConversationFilePublishV1, PersonalConversationFileReceiptV1,
    PersonalConversationGroupCreate, PersonalConversationGroupDissolve,
    PersonalConversationGroupReceipt, PersonalConversationPresentationCapabilitiesV1,
    PersonalConversationPresentationHistoryV1, PersonalConversationPrincipal, PersonalConversationPublish,
    PersonalConversationReceipt, PostgresConversationStore, ServerConversationError, ConversationSessionMutationOutcome,
};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::interconnect_runtime::{pdi, pdi_client};

#[path = "personal_conversation_commands/pending_intents.rs"]
mod pending_intents;
use pending_intents::{GroupOperation, PendingIntentStore};

pub(crate) const PROTOCOL_COMMAND: &str = "conversation.personal.invoke";
pub(crate) const CONTENT_ID: &str = "conversation.personal";
type Failure = (&'static str, bool);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PageArguments {
    cursor: Option<String>,
    #[serde(default = "page_limit")]
    limit: u16,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HistoryArguments {
    conversation_id: String,
    cursor: Option<String>,
    #[serde(default = "page_limit")]
    limit: u16,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProfileArguments {
    actor_id: String,
    source_device_id: String,
    source_workspace_id: String,
    revision: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReceiptArguments {
    mutation_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishArguments {
    conversation_id: String,
    mutation_id: String,
    body: String,
    reply_to_message_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContentPublishArguments {
    conversation_id: String,
    mutation_id: String,
    content: ConversationContentV1,
    reply_to_message_id: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ContentReceiptArguments {
    mutation_id: String,
    request_fingerprint: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArguments {}

fn page_limit() -> u16 {
    40
}
fn arguments<T: DeserializeOwned>(value: &Value) -> Result<T, Failure> {
    serde_json::from_value(value.clone())
        .map_err(|_| ("conversation.personal.request_invalid", false))
}
fn native_author(scope: &AuthenticatedInterconnectScope) -> PersonalConversationAuthor {
    PersonalConversationAuthor {
        actor_id: scope.native.native_principal_id.clone(),
        actor_kind: PersonalConversationActorKind::Human,
        display_name: scope.native.display_name.clone(),
        source_device_id: scope.native.device_id.clone(),
        source_workspace_id: scope.native.personal_workspace_id.clone(),
        avatar_data_url: None,
    }
}

enum Target {
    Local(String),
    Remote(pdi_client::VerifiedPdiTarget),
}
impl Target {
    fn capture(
        app: &AppHandle,
        scope: &AuthenticatedInterconnectScope,
        workspace: &str,
    ) -> Result<Self, Failure> {
        if workspace == scope.native.personal_workspace_id {
            let bytes = serde_json::to_vec(&(
                "conversation.personal.context.v1",
                &scope.epoch,
                &scope.native.owner_person_id,
                &scope.native.device_id,
                &scope.native.personal_workspace_id,
                &scope.native.native_principal_id,
                &scope.identity_public_key,
                &scope.device_public_key,
                scope.profile.workspace_database_key(),
            ))
            .map_err(|_| ("conversation.personal.binding_invalid", false))?;
            Ok(Self::Local(format!("{:x}", Sha256::digest(bytes))))
        } else {
            pdi_client::capture_verified_target(app, scope, workspace)
                .map(Self::Remote)
                .map_err(|code| (code, false))
        }
    }
    fn fence(&self) -> &str {
        match self {
            Self::Local(fence) => fence,
            Self::Remote(target) => target.request_fence(),
        }
    }
    fn is_local(&self) -> bool {
        matches!(self, Self::Local(_))
    }
    fn pending(
        &self,
        scope: &AuthenticatedInterconnectScope,
    ) -> Result<PendingIntentStore, Failure> {
        match self {
            Self::Local(_) => PendingIntentStore::for_scope(scope),
            Self::Remote(target) => PendingIntentStore::for_remote(
                scope,
                target.stable_namespace(),
                target.request_fence(),
            ),
        }
    }
}

fn validate_binding(request: &WorkspaceRemoteCapabilityInvokeRequest) -> Result<(), Failure> {
    request
        .validate()
        .map_err(|_| ("conversation.personal.request_invalid", false))?;
    if request.content_id != CONTENT_ID {
        return Err(("conversation.personal.binding_invalid", false));
    }
    let effect = match request.action.as_str() {
        "pdi.session_list" | "pdi.directory"
        | "pdi.live_poll"
        | "pdi.history"
        | "pdi.profile"
        | "pdi.receipt"
        | "pdi.content_capabilities"
        | "pdi.content_history_v1"
        | "pdi.content_receipt_v1"
        | "pdi.presentation_capabilities_v1"
        | "pdi.presentation_history_v1"
        | "pdi.file_capabilities_v1" | "pdi.file_prepare_v1" | "pdi.file_receipt_v1" | "pdi.file_metadata_v1"
        | "personal.author"
        | "personal.context"
        | "personal.pending"
        | "personal.roster"
        | "pdi.roster"
        | "pdi.participants"
        | "pdi.groups"
        | "pdi.group_members"
        | "pdi.group_receipt"
        | "personal.manage_groups" => RemoteRequestEffect::ReadOnly,
        "pdi.session_create" | "pdi.session_rename" | "pdi.session_close" | "pdi.publish"
        | "pdi.content_publish_v1"
        | "pdi.file_publish_v1"
        | "pdi.group_create"
        | "pdi.group_dissolve"
        | "personal.manage_group_dissolve" => RemoteRequestEffect::Mutation,
        _ => return Err(("conversation.personal.operation_denied", false)),
    };
    if request.effect != effect
        || (effect == RemoteRequestEffect::ReadOnly && request.idempotency_key.is_some())
    {
        return Err(("conversation.personal.request_invalid", false));
    }
    Ok(())
}

fn value<T: Serialize>(result: T, mutation: bool) -> Result<Value, Failure> {
    serde_json::to_value(result).map_err(|_| ("conversation.personal.result_invalid", mutation))
}

fn call<R: DeserializeOwned>(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &Target,
    operation: &str,
    payload: &impl Serialize,
    effect: RemoteRequestEffect,
    local: impl FnOnce(
        &PostgresConversationStore,
        &PersonalConversationPrincipal,
        &pdi::NativeLocalAdmission<'_>,
    ) -> Result<R, ServerConversationError>,
) -> Result<R, Failure> {
    match target {
        Target::Local(_) => pdi::with_native_owner(app, scope, local),
        Target::Remote(target) => {
            let result = pdi_client::invoke_remote(
                app,
                scope,
                target,
                operation,
                value(payload, false)?,
                effect,
            )?;
            serde_json::from_value(result).map_err(|_| {
                (
                    "conversation.personal.result_invalid",
                    effect == RemoteRequestEffect::Mutation,
                )
            })
        }
    }
}

fn call_session_mutation(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &Target,
    operation: &str,
    payload: &Value,
    local: impl FnOnce(&PostgresConversationStore, &PersonalConversationPrincipal, &pdi::NativeLocalAdmission<'_>)
        -> Result<ConversationSessionMutationOutcome, ServerConversationError>,
) -> Result<ConversationSessionMutationOutcome, Failure> {
    match target {
        Target::Local(_) => pdi::with_native_owner(app, scope, local),
        Target::Remote(target) => {
            let (data, origin) = pdi_client::invoke_remote_with_origin(
                app, scope, target, operation, payload.clone(), RemoteRequestEffect::Mutation,
            )?;
            let invalid = ("conversation.personal.result_invalid", true);
            Ok(ConversationSessionMutationOutcome {
                receipt: serde_json::from_value(data).map_err(|_| invalid)?,
                origin: origin.ok_or(invalid)?,
            })
        }
    }
}

fn group_receipt(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &Target,
    mutation_id: &str,
    fingerprint: Option<&str>,
    now: u64,
) -> Result<PersonalConversationGroupReceipt, Failure> {
    let payload = json!({"mutation_id":mutation_id,"expected_request_fingerprint":fingerprint});
    let receipt = call(
        app,
        scope,
        target,
        "pdi.group_receipt",
        &payload,
        RemoteRequestEffect::ReadOnly,
        |store, principal, admission| {
            store.personal_group_receipt(principal, admission, mutation_id, fingerprint, now)
        },
    )?;
    let returned_id = match &receipt {
        PersonalConversationGroupReceipt::Created { mutation_id, .. }
        | PersonalConversationGroupReceipt::Dissolved { mutation_id, .. }
        | PersonalConversationGroupReceipt::NotFound { mutation_id } => mutation_id,
    };
    if returned_id != mutation_id {
        return Err(("conversation.personal.result_invalid", false));
    }
    Ok(receipt)
}

fn content_capabilities(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &Target,
) -> Result<ConversationContentCapabilitiesV1, Failure> {
    let capabilities = call(
        app,
        scope,
        target,
        "pdi.content_capabilities",
        &json!({}),
        RemoteRequestEffect::ReadOnly,
        |_store, principal, admission| {
            let _guard = admission.enter(principal)?;
            Ok(ConversationContentCapabilitiesV1::default())
        },
    )?;
    validate_content_capabilities(&capabilities)?;
    Ok(capabilities)
}

fn presentation_capabilities(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &Target,
) -> Result<PersonalConversationPresentationCapabilitiesV1, Failure> {
    let capabilities: PersonalConversationPresentationCapabilitiesV1 = call(
        app,
        scope,
        target,
        "pdi.presentation_capabilities_v1",
        &json!({}),
        RemoteRequestEffect::ReadOnly,
        |_store, principal, admission| {
            let _guard = admission.enter(principal)?;
            Ok(PersonalConversationPresentationCapabilitiesV1::supported())
        },
    )?;
    if capabilities.version != 1 {
        return Err(("conversation.personal.result_invalid", false));
    }
    Ok(capabilities)
}

fn require_reply_support(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &Target,
    reply_to_message_id: Option<&str>,
) -> Result<(), Failure> {
    let Some(id) = reply_to_message_id else { return Ok(()); };
    if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        return Err(("conversation.personal.request_invalid", false));
    }
    if target.is_local() {
        return Ok(());
    }
    match presentation_capabilities(app, scope, target) {
        Ok(capabilities) if capabilities.reply_to_message_id => Ok(()),
        Ok(_) | Err(("remote.unsupported_operation" | "remote.capability_operation_unsupported", false)) => {
            Err(("conversation.personal.reply_unsupported", false))
        }
        Err(failure) => Err(failure),
    }
}

fn validate_content_capabilities(value: &ConversationContentCapabilitiesV1) -> Result<(), Failure> {
    let mut mime_types = std::collections::BTreeSet::new();
    if value.version != 1
        || value.capability != CONVERSATION_CONTENT_CAPABILITY
        || value.max_images == 0
        || value.max_images as usize > CONVERSATION_MEDIA_MAX_IMAGES
        || value.max_parts == 0
        || value.max_parts as usize > CONVERSATION_MEDIA_MAX_PARTS
        || value.max_media_bytes == 0
        || value.max_media_bytes > CONVERSATION_MEDIA_MAX_BYTES
        || value.mime_types.is_empty()
        || value.mime_types.iter().any(|mime| {
            !CONVERSATION_MEDIA_MIME_TYPES.contains(&mime.as_str()) || !mime_types.insert(mime)
        })
    {
        return Err(("conversation.personal.content_unsupported", false));
    }
    Ok(())
}

fn validate_content_budget(
    content: &ConversationContentV1,
    capabilities: &ConversationContentCapabilitiesV1,
) -> Result<(), Failure> {
    content
        .validate_message()
        .map_err(|_| ("conversation.personal.request_invalid", false))?;
    let images = content
        .parts
        .iter()
        .filter_map(|part| match part {
            ConversationContentPartV1::Attachment { attachment, .. } => Some(attachment),
            ConversationContentPartV1::Text { .. } => None,
        })
        .collect::<Vec<_>>();
    if content.parts.len() > capabilities.max_parts as usize
        || images.len() > capabilities.max_images as usize
        || images.iter().any(|attachment| {
            attachment.media_ref.byte_length > capabilities.max_media_bytes
                || !capabilities
                    .mime_types
                    .contains(&attachment.media_ref.mime_type)
        })
    {
        return Err(("conversation.personal.content_unsupported", false));
    }
    Ok(())
}

fn validate_owned_content(
    store: &yichen_transfer::ConversationAttachmentStore,
    person_id: &str,
    content: &ConversationContentV1,
    now: u64,
) -> Result<(), Failure> {
    for part in &content.parts {
        if let ConversationContentPartV1::Attachment { attachment, .. } = part {
            let owned = store
                .media_attachment(person_id, &attachment.media_ref, &attachment.metadata, now)
                .map_err(|error| (crate::map_conversation_transfer_error(error), false))?;
            if owned.display_name != attachment.display_name {
                return Err(("conversation.personal.request_invalid", false));
            }
        }
    }
    Ok(())
}

fn validate_content_receipt(
    receipt: &PersonalConversationContentReceiptV1,
    mutation_id: &str,
    fingerprint: &str,
    expected: Option<&PersonalConversationContentPublishV1>,
) -> Result<(), Failure> {
    let (version, returned_id, returned_fingerprint) = match receipt {
        PersonalConversationContentReceiptV1::Published {
            version,
            mutation_id,
            request_fingerprint,
            message,
        } => {
            if message.message.mutation_id.as_deref() != Some(mutation_id.as_str())
                || message.content.validate_message().is_err()
                || message.content.legacy_body() != message.message.body
                || !message.message.has_valid_reply_target_id()
                || expected.is_some_and(|intent| !intent.request.matches_message(&message.message) || message.content != intent.content)
            {
                return Err(("conversation.personal.mutation_conflict", false));
            }
            (version, mutation_id, request_fingerprint)
        }
        PersonalConversationContentReceiptV1::NotFound {
            version,
            mutation_id,
            request_fingerprint,
        } => (version, mutation_id, request_fingerprint),
    };
    if *version != 1 || returned_id != mutation_id || returned_fingerprint != fingerprint {
        return Err(("conversation.personal.mutation_conflict", false));
    }
    Ok(())
}

fn validate_file_receipt(
    receipt: &PersonalConversationFileReceiptV1,
    lookup: &yichen_contracts::ConversationFileReceiptArgumentsV1,
    expected: Option<&PersonalConversationFilePublishV1>,
) -> Result<(), Failure> {
    let conflict = ("conversation.personal.mutation_conflict", false);
    let (version, mutation_id, request_fingerprint) = match receipt {
        PersonalConversationFileReceiptV1::Published { version, mutation_id, request_fingerprint, message, files } => {
            if message.mutation_id.as_deref() != Some(mutation_id.as_str())
                || !message.has_valid_reply_target_id()
                || yichen_contracts::conversation_file_legacy_body("", files).is_err()
                || expected.is_some_and(|intent| !intent.request.matches_message(message) || intent.files != *files)
            {
                return Err(conflict);
            }
            (version, mutation_id, request_fingerprint)
        }
        PersonalConversationFileReceiptV1::NotFound { version, mutation_id, request_fingerprint } => {
            (version, mutation_id, request_fingerprint)
        }
    };
    if *version != 1 || mutation_id != &lookup.mutation_id || request_fingerprint != &lookup.request_fingerprint {
        return Err(conflict);
    }
    Ok(())
}

fn settle_definite_publish_rejection(
    pending: &PendingIntentStore,
    request: &PersonalConversationPublish,
    failure: Failure,
) -> Result<(), Failure> {
    if failure == ("conversation.target_offline", false)
        || (request.reply_to_message_id.is_some() && failure == ("workspace.not_found", false))
    {
        pending.discard_known_unpublished(&request.mutation_id)?;
    }
    Ok(())
}

fn content_receipt(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: &Target,
    lookup: &ContentReceiptArguments,
    expected: Option<&PersonalConversationContentPublishV1>,
    now: u64,
) -> Result<PersonalConversationContentReceiptV1, Failure> {
    if lookup.mutation_id.len() != 32
        || !lookup
            .mutation_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || lookup.request_fingerprint.len() != 64
        || !lookup
            .request_fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(("conversation.personal.request_invalid", false));
    }
    let receipt = call(
        app,
        scope,
        target,
        "pdi.content_receipt_v1",
        lookup,
        RemoteRequestEffect::ReadOnly,
        |store, principal, admission| {
            store.personal_content_receipt(
                principal,
                admission,
                &lookup.mutation_id,
                &lookup.request_fingerprint,
                now,
            )
        },
    )?;
    validate_content_receipt(
        &receipt,
        &lookup.mutation_id,
        &lookup.request_fingerprint,
        expected,
    )?;
    Ok(receipt)
}

/// Native-only UI entry. Remote targets come only from native verified Known
/// records; an echoed context fence is a stale-work guard, never an authority.
pub(crate) fn invoke(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    request: &WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<(WorkspaceRemoteCapabilityInvokeResult, Option<IdempotencyResult>), Failure> {
    validate_binding(request)?;
    let identity = app.state::<DesktopIdentityState>();
    identity
        .check_interconnect_scope(scope)
        .map_err(|code| (code, false))?;
    let target = Target::capture(app, scope, &request.workspace_id)?;
    if request.action.starts_with("personal.manage_") && !target.is_local() {
        return Err(("conversation.personal.operation_denied", false));
    }
    let mut args = request.arguments.clone();
    let map = args
        .as_object_mut()
        .ok_or(("conversation.personal.request_invalid", false))?;
    let expected = map.remove("expected_binding");
    if request.action == "personal.context" {
        if expected.is_some() {
            return Err(("conversation.personal.request_invalid", false));
        }
    } else if expected.as_ref().and_then(Value::as_str) != Some(target.fence()) {
        return Err(("conversation.personal.context_changed", false));
    }
    let now = crate::ipc::unix_time_ms()
        .map_err(|code| (code, false))?
        .max(1);
    let pending = target.pending(scope)?;
    let mutation = request.effect == RemoteRequestEffect::Mutation;
    let mut idempotency = None;
    let data = match request.action.as_str() {
        "pdi.live_poll" => {
            let args: pdi::LivePoll = arguments(&args)?;
            args.validate().map_err(|code| (code, false))?;
            value(
                call(
                    app,
                    scope,
                    &target,
                    "pdi.live_poll",
                    &args,
                    RemoteRequestEffect::ReadOnly,
                    |store, principal, admission| {
                        store.personal_live_poll(
                            principal,
                            admission,
                            &args.conversation_id,
                            &args.epoch,
                            now,
                        )
                    },
                )?,
                false,
            )?
        }
        "personal.context" => {
            arguments::<EmptyArguments>(&args)?;
            json!({"workspace_id":request.workspace_id,"binding_fence":target.fence(),
                "native_author":native_author(scope),"can_manage_groups":target.is_local()})
        }
        "personal.author" => {
            arguments::<EmptyArguments>(&args)?;
            value(native_author(scope), false)?
        }
        "personal.pending" => {
            arguments::<EmptyArguments>(&args)?;
            let (intents, group_intents, content_intents) = pending.snapshot_all()?;
            json!({"intents":intents,"group_intents":group_intents,"content_intents":content_intents,"file_intents":pending.file_intents()?})
        }
        "pdi.file_capabilities_v1"=>{
            arguments::<EmptyArguments>(&args)?;
            let caps:yichen_contracts::ConversationFilesCapabilitiesV1=call(app,scope,&target,"pdi.file_capabilities_v1",
                &json!({}),RemoteRequestEffect::ReadOnly,|_,_,_|Ok(yichen_contracts::ConversationFilesCapabilitiesV1::default()))?;
            value(caps,false)?
        }
        "pdi.file_prepare_v1"=>{
            let args:yichen_contracts::PersonalConversationFilePrepareArgumentsV1=arguments(&args)?;
            let result:yichen_contracts::ConversationFilePrepareResultV1=call(app,scope,&target,"pdi.file_prepare_v1",&args,RemoteRequestEffect::ReadOnly,
                |store,principal,admission|store.personal_file_prepare(principal,admission,&args.conversation_id,now))?;
            value(result,false)?
        }
        "pdi.file_metadata_v1"=>{
            let args:yichen_contracts::ConversationFileMetadataArgumentsV1=arguments(&args)?;
            let result:yichen_contracts::ConversationFileMetadataPageV1=call(app,scope,&target,"pdi.file_metadata_v1",&args,RemoteRequestEffect::ReadOnly,
                |store,principal,admission|store.personal_file_metadata(principal,admission,&args.conversation_id,&args.message_ids,now))?;
            value(result,false)?
        }
        "pdi.file_receipt_v1"=>{
            let args:yichen_contracts::ConversationFileReceiptArgumentsV1=arguments(&args)?;
            let frozen=pending.file(&args.mutation_id)?;
            if frozen.as_ref().is_some_and(|row|row.request_fingerprint!=args.request_fingerprint){
                return Err(("conversation.personal.mutation_conflict",false));
            }
            let receipt:PersonalConversationFileReceiptV1=call(app,scope,&target,"pdi.file_receipt_v1",&args,RemoteRequestEffect::ReadOnly,
                |store,principal,admission|store.personal_file_receipt(principal,admission,&args.mutation_id,&args.request_fingerprint,now))?;
            validate_file_receipt(&receipt, &args, frozen.as_ref().map(|row| &row.request))?;
            let acknowledged=pending.acknowledge_file(&receipt)?;
            if acknowledged && let Some(frozen)=frozen {
                if let Err(code)=crate::interconnect_runtime::conversation_files_native::complete_human_file_publication(app,scope,&request.workspace_id,
                    &frozen.request.request.conversation_id,&frozen.request.request.mutation_id,&frozen.request.files,now) {
                    crate::interconnect_debug::record("conversation.selected_source_held",Some(code),0,None,None);
                }
            }
            value(receipt,false)?
        }
        "pdi.file_publish_v1"=>{
            let args:yichen_contracts::PersonalConversationFilePublishArgumentsV1=arguments(&args)?;
            if request.idempotency_key.as_deref()!=Some(&args.mutation_id){return Err(("conversation.personal.request_invalid",false));}
            require_reply_support(app, scope, &target, args.reply_to_message_id.as_deref())?;
            let was_pending=pending.file(&args.mutation_id)?.is_some();
            let body=yichen_contracts::conversation_file_legacy_body(&args.text,&args.files).map_err(|_|("conversation.file_invalid",false))?;
            let intent=pending.prepare_file(PersonalConversationFilePublishV1 {version:1,request:PersonalConversationPublish {
                conversation_id:args.conversation_id,mutation_id:args.mutation_id,body,author:native_author(scope),
                reply_to_message_id:args.reply_to_message_id},files:args.files},now)?;
            let lookup=yichen_contracts::ConversationFileReceiptArgumentsV1 {mutation_id:intent.request.mutation_id.clone(),
                request_fingerprint:intent.request_fingerprint().map_err(|_|("conversation.file_invalid",false))?};
            let mut receipt:PersonalConversationFileReceiptV1=call(app,scope,&target,"pdi.file_receipt_v1",&lookup,RemoteRequestEffect::ReadOnly,
                |store,principal,admission|store.personal_file_receipt(principal,admission,&lookup.mutation_id,&lookup.request_fingerprint,now))?;
            validate_file_receipt(&receipt, &lookup, Some(&intent))?;
            if matches!(receipt,PersonalConversationFileReceiptV1::NotFound {..})&&!was_pending {
                let prepare=yichen_contracts::PersonalConversationFilePrepareArgumentsV1 {conversation_id:intent.request.conversation_id.clone()};
                let prepared:Result<yichen_contracts::ConversationFilePrepareResultV1,Failure>=call(app,scope,&target,"pdi.file_prepare_v1",&prepare,RemoteRequestEffect::ReadOnly,
                    |store,principal,admission|store.personal_file_prepare(principal,admission,&prepare.conversation_id,now));
                if let Err(failure)=prepared {
                    if failure==("conversation.files_target_unsupported",false){pending.discard_known_unpublished(&intent.request.mutation_id)?;}
                    return Err(failure);
                }
                crate::interconnect_runtime::conversation_files_native::prepare_human_files(app,scope,&request.workspace_id,
                    &intent.request.conversation_id,&intent.request.mutation_id,&intent.files).map_err(|(code,_)|(code,false))?;
                receipt=match call(app,scope,&target,"pdi.file_publish_v1",&intent,RemoteRequestEffect::Mutation,
                    |store,principal,admission|store.personal_file_publish(principal,admission,&intent,now)) {
                    Ok(receipt)=>receipt,
                    Err(failure)=>{
                        settle_definite_publish_rejection(&pending, &intent.request, failure)?;
                        return Err(failure);
                    }
                };
                validate_file_receipt(&receipt, &lookup, Some(&intent)).map_err(|(code, _)| (code, true))?;
                if !matches!(receipt, PersonalConversationFileReceiptV1::Published { .. }) {
                    return Err(("conversation.personal.result_invalid", true));
                }
            }
            if pending.acknowledge_file(&receipt)? {
                if let Err(code)=crate::interconnect_runtime::conversation_files_native::complete_human_file_publication(app,scope,&request.workspace_id,
                    &intent.request.conversation_id,&intent.request.mutation_id,&intent.files,now) {
                    crate::interconnect_debug::record("conversation.selected_source_held",Some(code),0,None,None);
                }
            }
            value(receipt,true)?
        }
        "pdi.content_capabilities" => {
            arguments::<EmptyArguments>(&args)?;
            value(content_capabilities(app, scope, &target)?, false)?
        }
        "pdi.presentation_capabilities_v1" => {
            arguments::<EmptyArguments>(&args)?;
            value(presentation_capabilities(app, scope, &target)?, false)?
        }
        "pdi.presentation_history_v1" => {
            let args: HistoryArguments = arguments(&args)?;
            let history: PersonalConversationPresentationHistoryV1 = call(
                app,
                scope,
                &target,
                "pdi.presentation_history_v1",
                &args,
                RemoteRequestEffect::ReadOnly,
                |store, principal, admission| {
                    store.personal_presentation_history(
                        principal, admission, &args.conversation_id, args.cursor.as_deref(), args.limit, now,
                    )
                },
            )?;
            // The device client already validated the authenticated remote page.
            if target.is_local() {
                history.validate_for(&args.conversation_id, args.cursor.as_deref(), args.limit)
                    .map_err(|_| ("conversation.personal.result_invalid", false))?;
            }
            value(history, false)?
        }
        "pdi.content_history_v1" => {
            let args: HistoryArguments = arguments(&args)?;
            let history: PersonalConversationContentHistoryV1 = call(
                app,
                scope,
                &target,
                "pdi.content_history_v1",
                &args,
                RemoteRequestEffect::ReadOnly,
                |store, principal, admission| {
                    store.personal_content_history(
                        principal,
                        admission,
                        &args.conversation_id,
                        args.cursor.as_deref(),
                        args.limit,
                        now,
                    )
                },
            )?;
            if history.version != 1
                || history.messages.iter().any(|entry| {
                    entry.message.conversation_id != args.conversation_id
                        || entry.message.reply_to_message_id.is_some()
                        || entry.content.validate_message().is_err()
                        || entry.content.legacy_body() != entry.message.body
                })
            {
                return Err(("conversation.personal.result_invalid", false));
            }
            value(history, false)?
        }
        "pdi.content_receipt_v1" => {
            let lookup: ContentReceiptArguments = arguments(&args)?;
            let frozen = pending.content(&lookup.mutation_id)?;
            if frozen
                .as_ref()
                .is_some_and(|intent| intent.request_fingerprint != lookup.request_fingerprint)
            {
                return Err(("conversation.personal.mutation_conflict", false));
            }
            let receipt = content_receipt(
                app,
                scope,
                &target,
                &lookup,
                frozen.as_ref().map(|intent| &intent.request),
                now,
            )?;
            if matches!(receipt,PersonalConversationContentReceiptV1::Published {..}) && let Some(frozen)=&frozen {
                if let Err(code)=crate::interconnect_runtime::conversation_media_native::complete_human_content_publication(app,scope,&request.workspace_id,
                    &frozen.request.request.conversation_id,&frozen.request.request.mutation_id,&frozen.request.content,now) {
                    crate::interconnect_debug::record("conversation.selected_source_held",Some(code),0,None,None);
                }
            }
            if let Err(failure) = pending.acknowledge_content(&receipt)
                && failure.0 == "conversation.personal.mutation_conflict"
            {
                return Err(failure);
            }
            value(receipt, false)?
        }
        "pdi.content_publish_v1" => {
            let args: ContentPublishArguments = arguments(&args)?;
            if request.idempotency_key.as_deref() != Some(args.mutation_id.as_str()) {
                return Err(("conversation.personal.request_invalid", false));
            }
            require_reply_support(app, scope, &target, args.reply_to_message_id.as_deref())?;
            let capabilities = content_capabilities(app, scope, &target)?;
            validate_content_budget(&args.content, &capabilities)?;
            validate_owned_content(
                &app.state::<yichen_transfer::ConversationAttachmentStore>(),
                &scope.native.owner_person_id,
                &args.content,
                now,
            )?;
            let intent = pending.prepare_content(
                PersonalConversationContentPublishV1 {
                    version: 1,
                    request: PersonalConversationPublish {
                        conversation_id: args.conversation_id,
                        mutation_id: args.mutation_id,
                        body: args.content.legacy_body(),
                        author: native_author(scope),
                        reply_to_message_id: args.reply_to_message_id,
                    },
                    content: args.content,
                },
                now,
            )?;
            identity
                .check_interconnect_scope(scope)
                .map_err(|code| (code, false))?;
            let lookup = ContentReceiptArguments {
                mutation_id: intent.request.mutation_id.clone(),
                request_fingerprint: pdi_relay_canonical_sha256(&intent)
                    .map_err(|_| ("conversation.personal.request_invalid", false))?,
            };
            let receipt = content_receipt(app, scope, &target, &lookup, Some(&intent), now)?;
            let (receipt, attempted) = if matches!(
                receipt,
                PersonalConversationContentReceiptV1::NotFound { .. }
            ) {
                crate::interconnect_runtime::conversation_media_native::prepare_human_content_media(
                    app,
                    scope,
                    &request.workspace_id,
                    &intent.request.conversation_id,
                    &intent.request.mutation_id,
                    &intent.content,
                )
                .map_err(|(code, _)| (code, false))?;
                identity
                    .check_interconnect_scope(scope)
                    .map_err(|code| (code, false))?;
                let published = call(
                    app,
                    scope,
                    &target,
                    "pdi.content_publish_v1",
                    &intent,
                    RemoteRequestEffect::Mutation,
                    |store, principal, admission| {
                        store.personal_content_publish(principal, admission, &intent, now)
                    },
                ).or_else(|failure|{
                    settle_definite_publish_rejection(&pending, &intent.request, failure)?;
                    Err(failure)
                })?;
                (published, true)
            } else {
                (receipt, false)
            };
            validate_content_receipt(
                &receipt,
                &lookup.mutation_id,
                &lookup.request_fingerprint,
                Some(&intent),
            )
            .map_err(|(code, _)| (code, attempted))?;
            if !matches!(
                receipt,
                PersonalConversationContentReceiptV1::Published { .. }
            ) {
                return Err(("conversation.personal.result_invalid", attempted));
            }
            if let Err(code)=crate::interconnect_runtime::conversation_media_native::complete_human_content_publication(app,scope,
                &request.workspace_id,&intent.request.conversation_id,&intent.request.mutation_id,&intent.content,now) {
                crate::interconnect_debug::record("conversation.selected_source_held",Some(code),0,None,None);
            }
            if let Err(failure) = pending.acknowledge_content(&receipt)
                && failure.0 == "conversation.personal.mutation_conflict"
            {
                return Err((failure.0, attempted));
            }
            value(receipt, true)?
        }
        "personal.roster" | "pdi.roster" => {
            arguments::<EmptyArguments>(&args)?;
            let roster = match &target {
                Target::Local(_) => pdi::native_personal_roster(app, scope)?,
                Target::Remote(remote) => {
                    let result = pdi_client::invoke_remote(
                        app,
                        scope,
                        remote,
                        "pdi.roster",
                        json!({}),
                        RemoteRequestEffect::ReadOnly,
                    )?;
                    serde_json::from_value::<PdiPersonalRosterV1>(result)
                        .map_err(|_| ("conversation.personal.result_invalid", false))?
                }
            };
            roster
                .validate()
                .map_err(|_| ("conversation.personal.result_invalid", false))?;
            value(roster, false)?
        }
        "pdi.directory" => {
            let args: PageArguments = arguments(&args)?;
            value(
                call(
                    app,
                    scope,
                    &target,
                    "pdi.directory",
                    &args,
                    RemoteRequestEffect::ReadOnly,
                    |store, principal, admission| {
                        store.personal_directory(
                            principal,
                            admission,
                            args.cursor.as_deref(),
                            args.limit,
                            now,
                        )
                    },
                )?,
                false,
            )?
        }
        "pdi.session_list" => {
            let args: yichen_contracts::ConversationSessionListRequestV1 = arguments(&args)?;
            value(call(app, scope, &target, "pdi.session_list", &args, RemoteRequestEffect::ReadOnly,
                |store, principal, admission| store.personal_session_list(principal, admission, &args, now))?, false)?
        }
        action @ ("pdi.session_create" | "pdi.session_rename" | "pdi.session_close") => {
            let id = request.idempotency_key.as_deref().filter(|id|
                args.get("mutation_id").and_then(Value::as_str) == Some(*id),
            ).ok_or(("conversation.personal.request_invalid", false))?;
            let result = match action {
                "pdi.session_create" => {
                    let selected = arguments::<yichen_contracts::ConversationSessionCreateRequestV1>(&args)?;
                    call_session_mutation(app, scope, &target, action, &args,
                        |store, principal, admission| store.personal_session_create(principal, admission, &selected, now))?
                }
                "pdi.session_rename" => {
                    let selected = arguments::<yichen_contracts::ConversationSessionRenameRequestV1>(&args)?;
                    call_session_mutation(app, scope, &target, action, &args,
                        |store, principal, admission| store.personal_session_rename(principal, admission, &selected, now))?
                }
                _ => {
                    let selected = arguments::<yichen_contracts::ConversationSessionCloseRequestV1>(&args)?;
                    call_session_mutation(app, scope, &target, action, &args,
                        |store, principal, admission| store.personal_session_close(principal, admission, &selected, now))?
                }
            };
            idempotency = Some(IdempotencyResult::new(id, result.origin)
                .map_err(|_| ("conversation.personal.result_invalid", true))?);
            value(result.receipt, true)?
        }
        "pdi.history" => {
            let args: HistoryArguments = arguments(&args)?;
            value(
                call(
                    app,
                    scope,
                    &target,
                    "pdi.history",
                    &args,
                    RemoteRequestEffect::ReadOnly,
                    |store, principal, admission| {
                        store.personal_history(
                            principal,
                            admission,
                            &args.conversation_id,
                            args.cursor.as_deref(),
                            args.limit,
                            now,
                        )
                    },
                )?,
                false,
            )?
        }
        "pdi.profile" => {
            let args: ProfileArguments = arguments(&args)?;
            value(
                call(
                    app,
                    scope,
                    &target,
                    "pdi.profile",
                    &args,
                    RemoteRequestEffect::ReadOnly,
                    |store, principal, admission| {
                        store.personal_profile(
                            principal,
                            admission,
                            &args.actor_id,
                            &args.source_device_id,
                            &args.source_workspace_id,
                            args.revision.as_deref(),
                            now,
                        )
                    },
                )?,
                false,
            )?
        }
        "pdi.receipt" => {
            let args: ReceiptArguments = arguments(&args)?;
            let receipt: PersonalConversationReceipt = call(
                app,
                scope,
                &target,
                "pdi.receipt",
                &args,
                RemoteRequestEffect::ReadOnly,
                |store, principal, admission| {
                    store.personal_receipt(principal, admission, &args.mutation_id, now)
                },
            )?;
            if let Err(failure) = pending.acknowledge_published(&receipt)
                && failure.0 == "conversation.personal.mutation_conflict"
            {
                return Err(failure);
            }
            value(receipt, false)?
        }
        "pdi.publish" => {
            let args: PublishArguments = arguments(&args)?;
            if request.idempotency_key.as_deref() != Some(args.mutation_id.as_str()) {
                return Err(("conversation.personal.request_invalid", false));
            }
            require_reply_support(app, scope, &target, args.reply_to_message_id.as_deref())?;
            let intent = pending.prepare(
                PersonalConversationPublish {
                    conversation_id: args.conversation_id,
                    mutation_id: args.mutation_id,
                    body: args.body,
                    author: native_author(scope),
                    reply_to_message_id: args.reply_to_message_id,
                },
                now,
            )?;
            // All pending file I/O remains outside native identity/SQL guards.
            identity
                .check_interconnect_scope(scope)
                .map_err(|code| (code, false))?;
            let lookup = ReceiptArguments {
                mutation_id: intent.mutation_id.clone(),
            };
            let receipt: PersonalConversationReceipt = call(
                app,
                scope,
                &target,
                "pdi.receipt",
                &lookup,
                RemoteRequestEffect::ReadOnly,
                |store, principal, admission| {
                    store.personal_receipt(principal, admission, &intent.mutation_id, now)
                },
            )?;
            let (receipt, attempted) = match receipt {
                PersonalConversationReceipt::Published { .. } => (receipt, false),
                PersonalConversationReceipt::NotFound { .. } => (
                    call(
                        app,
                        scope,
                        &target,
                        "pdi.publish",
                        &intent,
                        RemoteRequestEffect::Mutation,
                        |store, principal, admission| {
                            store.personal_publish(principal, admission, &intent, now)
                        },
                    ).or_else(|failure|{
                        settle_definite_publish_rejection(&pending, &intent, failure)?;
                        Err(failure)
                    })?,
                    true,
                ),
            };
            if let PersonalConversationReceipt::Published {
                mutation_id,
                message,
            } = &receipt
            {
                if mutation_id != &intent.mutation_id
                    || !intent.matches_message(message)
                {
                    return Err(("conversation.personal.mutation_conflict", attempted));
                }
                let _ = pending.acknowledge_published(&receipt);
            } else {
                return Err(("conversation.personal.result_invalid", attempted));
            }
            value(receipt, true)?
        }
        "pdi.participants" | "pdi.groups" | "personal.manage_groups" => {
            let args: PageArguments = arguments(&args)?;
            match request.action.as_str() {
                "pdi.participants" => value(
                    call(
                        app,
                        scope,
                        &target,
                        "pdi.participants",
                        &args,
                        RemoteRequestEffect::ReadOnly,
                        |store, principal, admission| {
                            store.personal_participants(
                                principal,
                                admission,
                                args.cursor.as_deref(),
                                args.limit,
                                now,
                            )
                        },
                    )?,
                    false,
                )?,
                "pdi.groups" => value(
                    call(
                        app,
                        scope,
                        &target,
                        "pdi.groups",
                        &args,
                        RemoteRequestEffect::ReadOnly,
                        |store, principal, admission| {
                            store.personal_groups(
                                principal,
                                admission,
                                args.cursor.as_deref(),
                                args.limit,
                                now,
                            )
                        },
                    )?,
                    false,
                )?,
                _ => value(
                    pdi::with_native_owner(app, scope, |store, principal, admission| {
                        store.personal_manage_groups(
                            principal,
                            admission,
                            args.cursor.as_deref(),
                            args.limit,
                            now,
                        )
                    })?,
                    false,
                )?,
            }
        }
        "pdi.group_members" => {
            let args: HistoryArguments = arguments(&args)?;
            value(
                call(
                    app,
                    scope,
                    &target,
                    "pdi.group_members",
                    &args,
                    RemoteRequestEffect::ReadOnly,
                    |store, principal, admission| {
                        store.personal_group_members(
                            principal,
                            admission,
                            &args.conversation_id,
                            args.cursor.as_deref(),
                            args.limit,
                            now,
                        )
                    },
                )?,
                false,
            )?
        }
        "pdi.group_receipt" => {
            let args: ReceiptArguments = arguments(&args)?;
            let operation = pending.group(&args.mutation_id)?;
            let fingerprint = operation
                .as_ref()
                .map(GroupOperation::fingerprint)
                .transpose()?;
            let receipt = group_receipt(
                app,
                scope,
                &target,
                &args.mutation_id,
                fingerprint.as_deref(),
                now,
            )?;
            if let Some(fingerprint) = fingerprint {
                let _ = pending.acknowledge_group(&receipt, &fingerprint)?;
            }
            value(receipt, false)?
        }
        "pdi.group_create" | "pdi.group_dissolve" | "personal.manage_group_dissolve" => {
            let operation = if request.action == "pdi.group_create" {
                GroupOperation::GroupCreate {
                    request: arguments::<PersonalConversationGroupCreate>(&args)?,
                    author: native_author(scope),
                }
            } else {
                let group_request = arguments::<PersonalConversationGroupDissolve>(&args)?;
                if request.action == "personal.manage_group_dissolve" {
                    GroupOperation::ManageGroupDissolve {
                        request: group_request,
                        author: native_author(scope),
                    }
                } else {
                    GroupOperation::GroupDissolve {
                        request: group_request,
                        author: native_author(scope),
                    }
                }
            };
            if request.idempotency_key.as_deref() != Some(operation.mutation_id()) {
                return Err(("conversation.personal.request_invalid", false));
            }
            let operation = pending.prepare_group(operation, now)?;
            identity
                .check_interconnect_scope(scope)
                .map_err(|code| (code, false))?;
            let fingerprint = operation.fingerprint()?;
            let receipt = group_receipt(
                app,
                scope,
                &target,
                operation.mutation_id(),
                Some(&fingerprint),
                now,
            )?;
            let receipt = if matches!(receipt, PersonalConversationGroupReceipt::NotFound { .. }) {
                match &operation {
                    GroupOperation::GroupCreate { request, .. } => {
                        let _: PersonalConversationGroupReceipt = call(
                            app,
                            scope,
                            &target,
                            "pdi.group_create",
                            request,
                            RemoteRequestEffect::Mutation,
                            |store, principal, admission| {
                                store.personal_create_group(principal, admission, request, now)
                            },
                        )?;
                    }
                    GroupOperation::GroupDissolve { request, .. } => {
                        let _: PersonalConversationGroupReceipt = call(
                            app,
                            scope,
                            &target,
                            "pdi.group_dissolve",
                            request,
                            RemoteRequestEffect::Mutation,
                            |store, principal, admission| {
                                store.personal_dissolve_group(
                                    principal,
                                    admission,
                                    request,
                                    PersonalConversationGroupAuthority::Creator,
                                    now,
                                )
                            },
                        )?;
                    }
                    GroupOperation::ManageGroupDissolve { request, .. } => {
                        if !target.is_local() {
                            return Err(("conversation.personal.operation_denied", false));
                        }
                        pdi::with_native_owner(app, scope, |store, principal, admission| {
                            store.personal_dissolve_group(
                                principal,
                                admission,
                                request,
                                PersonalConversationGroupAuthority::LocalHost,
                                now,
                            )
                        })?;
                    }
                }
                // A read failure after the accepted mutation is never no-effect.
                group_receipt(
                    app,
                    scope,
                    &target,
                    operation.mutation_id(),
                    Some(&fingerprint),
                    now,
                )
                .map_err(|(code, _)| (code, true))?
            } else {
                receipt
            };
            let _ = pending
                .acknowledge_group(&receipt, &fingerprint)
                .map_err(|(code, _)| (code, true))?;
            value(receipt, true)?
        }
        _ => return Err(("conversation.personal.operation_denied", false)),
    };
    if matches!(request.action.as_str(), "pdi.session_list" | "pdi.session_create" | "pdi.session_rename" | "pdi.session_close") {
        crate::remote_capability_commands::validate_managed_session_result(
            yichen_contracts::ConversationSessionAuthorityV1::Personal,
            &request.workspace_id, &request.action, &args, &data,
        ).map_err(|_| ("conversation.personal.result_invalid", mutation))?;
    }
    identity
        .check_interconnect_scope(scope)
        .map_err(|code| (code, mutation))?;
    let result = WorkspaceRemoteCapabilityInvokeResult {
        content_id: CONTENT_ID.to_owned(),
        action: request.action.clone(),
        data,
    };
    result
        .validate()
        .map_err(|_| ("conversation.personal.result_invalid", mutation))?;
    Ok((result, idempotency))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn personal_conversation_arguments_never_accept_browser_authority() {
        let publish =
            json!({"conversation_id":"1".repeat(32),"mutation_id":"2".repeat(32),"body":"hello"});
        assert!(arguments::<PublishArguments>(&publish).is_ok());
        for key in ["author", "authority", "actor_id", "session_handle", "ack"] {
            let mut forged = publish.clone();
            forged[key] = json!({});
            assert!(arguments::<PublishArguments>(&forged).is_err(), "{key}");
        }
        assert!(arguments::<EmptyArguments>(&json!({"authority":true})).is_err());
    }

    #[test]
    fn personal_live_ui_entry_is_only_the_existing_readonly_command() {
        let mut request:WorkspaceRemoteCapabilityInvokeRequest=serde_json::from_value(json!({
            "workspace_id":"1".repeat(32),"content_id":CONTENT_ID,"action":"pdi.live_poll",
            "effect":"read_only","arguments":{"conversation_id":"2".repeat(32),"epoch":"view-1","expected_binding":"3".repeat(64)}
        })).unwrap();
        assert!(validate_binding(&request).is_ok());
        request.effect = RemoteRequestEffect::Mutation;
        assert!(validate_binding(&request).is_err());
        request.effect = RemoteRequestEffect::ReadOnly;
        request.idempotency_key = Some("4".repeat(32));
        assert!(validate_binding(&request).is_err());
    }

    fn content_intent() -> PersonalConversationContentPublishV1 {
        let content =
            ConversationContentV1::from_legacy_text(&"3".repeat(32), "synthetic human content");
        PersonalConversationContentPublishV1 {
            version: 1,
            request: PersonalConversationPublish {
                conversation_id: "1".repeat(32),
                mutation_id: "2".repeat(32),
                body: content.legacy_body(),
                reply_to_message_id: None,
                author: PersonalConversationAuthor {
                    actor_id: "4".repeat(64),
                    actor_kind: PersonalConversationActorKind::Human,
                    display_name: "Synthetic Human".into(),
                    source_device_id: "5".repeat(32),
                    source_workspace_id: "6".repeat(32),
                    avatar_data_url: None,
                },
            },
            content,
        }
    }

    #[test]
    fn personal_content_arguments_do_not_accept_browser_authority_paths_or_legacy_body() {
        let original = content_intent();
        let valid = json!({"conversation_id":original.request.conversation_id,
            "mutation_id":original.request.mutation_id,"content":original.content});
        assert!(arguments::<ContentPublishArguments>(&valid).is_ok());
        for key in [
            "author",
            "body",
            "path",
            "data_base64",
            "authority",
            "request_fingerprint",
        ] {
            let mut forged = valid.clone();
            forged[key] = json!("forged");
            assert!(
                arguments::<ContentPublishArguments>(&forged).is_err(),
                "{key}"
            );
        }
        let lookup = json!({"mutation_id":"2".repeat(32),"request_fingerprint":"a".repeat(64)});
        assert!(arguments::<ContentReceiptArguments>(&lookup).is_ok());
        assert!(
            arguments::<ContentReceiptArguments>(&json!({"mutation_id":"2".repeat(32)})).is_err()
        );
        let mut path_content = valid.clone();
        path_content["content"]["path"] = json!("C:/private.png");
        assert!(arguments::<ContentPublishArguments>(&path_content).is_err());
    }

    #[test]
    fn personal_content_ui_commands_keep_effect_and_existing_text_namespace_separate() {
        for action in [
            "pdi.content_capabilities",
            "pdi.content_history_v1",
            "pdi.content_receipt_v1",
            "pdi.presentation_capabilities_v1",
            "pdi.presentation_history_v1",
        ] {
            let mut request: WorkspaceRemoteCapabilityInvokeRequest =
                serde_json::from_value(json!({
                    "workspace_id":"1".repeat(32),"content_id":CONTENT_ID,"action":action,
                    "effect":"read_only","arguments":{}
                }))
                .unwrap();
            assert!(validate_binding(&request).is_ok(), "{action}");
            request.effect = RemoteRequestEffect::Mutation;
            assert!(validate_binding(&request).is_err());
        }
        let mut request: WorkspaceRemoteCapabilityInvokeRequest = serde_json::from_value(json!({
            "workspace_id":"1".repeat(32),"content_id":CONTENT_ID,"action":"pdi.content_publish_v1",
            "effect":"mutation","arguments":{},"idempotency_key":"2".repeat(32)
        }))
        .unwrap();
        assert!(validate_binding(&request).is_ok());
        request.effect = RemoteRequestEffect::ReadOnly;
        assert!(validate_binding(&request).is_err());
        request.action = "pdi.content_publish".into();
        assert!(
            validate_binding(&request).is_err(),
            "an unversioned alias must not enter the new protocol"
        );
    }

    #[test]
    fn personal_content_capability_and_human_message_budget_fail_closed() {
        let capabilities = ConversationContentCapabilitiesV1::default();
        assert!(validate_content_capabilities(&capabilities).is_ok());
        let mut wrong = capabilities.clone();
        wrong.capability = "conversation.text.v1".into();
        assert!(validate_content_capabilities(&wrong).is_err());
        let mut wrong = capabilities.clone();
        wrong.max_images = 5;
        assert!(validate_content_capabilities(&wrong).is_err());
        let mut wrong = capabilities.clone();
        wrong.mime_types.push("image/svg+xml".into());
        assert!(validate_content_capabilities(&wrong).is_err());
        let valid = content_intent().content;
        assert!(validate_content_budget(&valid, &capabilities).is_ok());
        let large = ConversationContentV1::from_legacy_text(&"3".repeat(32), &"x".repeat(4_001));
        assert!(validate_content_budget(&large, &capabilities).is_err());
    }

    #[test]
    fn personal_content_receipt_checks_full_request_not_only_body_hash() {
        let mut intent = content_intent();
        intent.request.reply_to_message_id = Some("a".repeat(32));
        let fingerprint = pdi_relay_canonical_sha256(&intent).unwrap();
        let receipt = PersonalConversationContentReceiptV1::Published {
            version: 1,
            mutation_id: intent.request.mutation_id.clone(),
            request_fingerprint: fingerprint.clone(),
            message: yichen_server::PersonalConversationContentMessageV1 {
                message: yichen_server::PersonalConversationMessage {
                    message_id: "7".repeat(32),
                    mutation_id: Some(intent.request.mutation_id.clone()),
                    conversation_id: intent.request.conversation_id.clone(),
                    reply_to_message_id: intent.request.reply_to_message_id.clone(),
                    body: intent.request.body.clone(),
                    created_at_ms: 1,
                    author: intent.request.author.clone(),
                },
                content: intent.content.clone(),
            },
        };
        assert!(
            validate_content_receipt(
                &receipt,
                &intent.request.mutation_id,
                &fingerprint,
                Some(&intent)
            )
            .is_ok()
        );
        for field in [
            "version",
            "fingerprint",
            "conversation",
            "reply_to_message_id",
            "author",
            "part_id",
        ] {
            let mut wrong = receipt.clone();
            let PersonalConversationContentReceiptV1::Published {
                version,
                request_fingerprint,
                message,
                ..
            } = &mut wrong
            else {
                unreachable!()
            };
            match field {
                "version" => *version = 2,
                "fingerprint" => *request_fingerprint = "0".repeat(64),
                "conversation" => message.message.conversation_id = "0".repeat(32),
                "reply_to_message_id" => message.message.reply_to_message_id = Some("b".repeat(32)),
                "author" => message.message.author.source_workspace_id = "0".repeat(32),
                _ => {
                    let ConversationContentPartV1::Text { part_id, .. } =
                        &mut message.content.parts[0]
                    else {
                        unreachable!()
                    };
                    *part_id = "different-part-same-text".into();
                }
            }
            assert!(
                validate_content_receipt(
                    &wrong,
                    &intent.request.mutation_id,
                    &fingerprint,
                    Some(&intent)
                )
                .is_err(),
                "{field}"
            );
        }
        let not_found = PersonalConversationContentReceiptV1::NotFound {
            version: 1,
            mutation_id: intent.request.mutation_id.clone(),
            request_fingerprint: fingerprint.clone(),
        };
        assert!(
            validate_content_receipt(
                &not_found,
                &intent.request.mutation_id,
                &fingerprint,
                Some(&intent)
            )
            .is_ok()
        );
        assert!(
            validate_content_receipt(
                &not_found,
                &intent.request.mutation_id,
                &"0".repeat(64),
                Some(&intent)
            )
            .is_err()
        );
    }
}
