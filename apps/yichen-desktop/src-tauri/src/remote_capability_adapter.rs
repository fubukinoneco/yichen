use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use crate::interconnect_runtime::server_content_profile::ServerContentProfile;
use yichen_contracts::{
    CONVERSATION_GUEST_AI_ACK_ACTION, CONVERSATION_GUEST_AI_PULL_ACTION,
    CONVERSATION_GUEST_AI_REGISTER_ACTION, mobile_server_guest_operation,
    ComponentServiceMode, IdempotencyContext, IdempotencyResultOrigin, RemoteRequestEffect,
    ServerContentKind, ServerConversationContentMessagePageV1, ServerConversationDirectoryRequest,
    ServerConversationGuestAiAckRequest,
    ServerConversationGuestAiDirectoryRequest, ServerConversationGuestAiPublishRequest,
    ServerConversationGuestAiPullRequest, ServerConversationGuestAiRegisterRequest,
    ServerConversationGuestAiStatusRequest, ServerConversationMessage, ServerConversationMessagePage,
    ServerConversationMessageSendRequest,
    ServerConversationMessageTarget, ServerConversationMessagesRequest,
    ServerConversationPresenceDraft, ServerConversationPresenceUpdateRequest,
    ServerConversationReadRequest, ServerConversationSessionRequest,
    ServerConversationThreadListRequest, ServerForumReplyCreateRequest, ServerForumSessionRequest,
    ServerForumThreadCreateRequest, ServerPixelRoomContentDeleteRequest,
    ServerPixelRoomContentModerateRequest, ServerPixelRoomContentPayload,
    ServerPixelRoomContentState, ServerPixelRoomContentUpsertRequest,
    ServerPixelRoomContentsListRequest, ServerPixelRoomDocumentGetRequest,
    ServerPixelRoomDocumentUpdateRequest, ServerPixelRoomPresenceDraft,
    ServerPixelRoomPresenceListRequest, ServerPixelRoomPresenceUpdateRequest,
    ServerPixelRoomReadUpdateRequest, ServerPixelRoomSessionRequest,
    ServerPixelRoomSnapshotRequest, ServerPixelRoomWorldActorKind, ServerPixelRoomWorldChannel,
    ServerPixelRoomWorldPresenceDraft, ServerPixelRoomWorldPresenceUpdateRequest,
    ServerPixelRoomWorldReadRequest, ServerRoleKind, ServerSessionEstablished, WorkspaceEntryKind,
    WorkspaceFixedModuleKind, WorkspaceModuleServiceMode, WorkspacePageAvailability,
    WorkspacePageDeclaration, WorkspaceRemoteCapabilityInvokeRequest,
    WorkspaceRemoteCapabilityInvokeResult,
};
use yichen_server::{
    PostgresConversationStore, PostgresForumStore, PostgresPixelRoomStore, ServerConversationError,
    ServerConversationErrorKind, ServerForumError, ServerForumErrorKind, ServerPixelRoomError,
    ServerPixelRoomErrorKind,
};

pub const SERVER_CONVERSATION_CONTENT_ID: &str = "server.conversation";
pub const CONVERSATION_DIRECTORY_ACTION: &str = "conversation.directory";
pub const CONVERSATION_ROSTER_ACTION: &str = "conversation.roster";
pub const CONVERSATION_THREADS_LIST_ACTION: &str = "conversation.threads_list";
pub const CONVERSATION_MESSAGES_LIST_ACTION: &str = "conversation.messages_list";
pub const CONVERSATION_MESSAGE_SEND_ACTION: &str = "conversation.message_send";
pub const CONVERSATION_MESSAGE_RECEIPT_ACTION: &str = "conversation.message_receipt";
pub const CONVERSATION_READ_UPDATE_ACTION: &str = "conversation.read_update";
pub const CONVERSATION_PRESENCE_UPDATE_ACTION: &str = "conversation.presence_update";
pub const CONVERSATION_GROUP_CREATE_ACTION: &str = "conversation.group_create";
pub const CONVERSATION_GROUP_DISSOLVE_ACTION: &str = "conversation.group_dissolve";
pub const CONVERSATION_THREAD_MEMBERS_ACTION: &str = "conversation.thread_members";
pub const CONVERSATION_GROUP_MANAGE_LIST_ACTION: &str = "conversation.group_manage_list";
pub const CONVERSATION_GROUP_MANAGE_DISSOLVE_ACTION: &str = "conversation.group_manage_dissolve";
pub const CONVERSATION_GUEST_AI_DIRECTORY_ACTION: &str = "conversation.guest_ai_directory";
pub const CONVERSATION_GUEST_AI_PUBLISH_ACTION: &str = "conversation.guest_ai_publish";
pub const CONVERSATION_GUEST_AI_STATUS_ACTION: &str = "conversation.guest_ai_status";

#[path = "conversation_group_adapter.rs"]
mod group_adapter;
use group_adapter::ConversationExecutionOrigin;
#[path = "conversation_receipt_adapter.rs"]
mod receipt_adapter;
#[path = "conversation_content_adapter.rs"]
mod content_adapter;
#[path = "conversation_guest_media_adapter.rs"]
mod guest_media_adapter;
#[path = "conversation_file_adapter.rs"]
mod file_adapter;
#[path = "pixel_room_appearance_adapter.rs"]
mod appearance_adapter;
#[path = "pixel_room_map_adapter.rs"]
mod map_adapter;
pub const SERVER_FORUM_CONTENT_ID: &str = "server.forum";
pub const FORUM_BOARDS_LIST_ACTION: &str = "forum.boards_list";
pub const FORUM_TAGS_LIST_ACTION: &str = "forum.tags_list";
pub const FORUM_THREADS_LIST_ACTION: &str = "forum.threads_list";
pub const FORUM_THREAD_GET_ACTION: &str = "forum.thread_get";
pub const FORUM_THREAD_CREATE_ACTION: &str = "forum.thread_create";
pub const FORUM_LATEST_POSTS_ACTION: &str = "forum.latest_posts";
pub const FORUM_REPLY_CREATE_ACTION: &str = "forum.reply_create";
pub const SERVER_PIXEL_ROOM_CONTENT_ID: &str = "server.pixel_room";
pub const PIXEL_ROOM_SNAPSHOT_ACTION: &str = "pixel_room.snapshot";
pub const PIXEL_ROOM_DOCUMENT_GET_ACTION: &str = "pixel_room.document_get";
pub const PIXEL_ROOM_CONTENTS_LIST_ACTION: &str = "pixel_room.contents_list";
pub const PIXEL_ROOM_PRESENCE_LIST_ACTION: &str = "pixel_room.presence_list";
pub const PIXEL_ROOM_DOCUMENT_UPDATE_ACTION: &str = "pixel_room.document_update";
pub const PIXEL_ROOM_CONTENT_UPSERT_ACTION: &str = "pixel_room.content_upsert";
pub const PIXEL_ROOM_CONTENT_DELETE_ACTION: &str = "pixel_room.content_delete";
pub const PIXEL_ROOM_READ_UPDATE_ACTION: &str = "pixel_room.read_update";
pub const PIXEL_ROOM_PRESENCE_UPDATE_ACTION: &str = "pixel_room.presence_update";
pub const PIXEL_ROOM_CONTENT_MODERATE_ACTION: &str = "pixel_room.content_moderate";
pub const PIXEL_ROOM_WORLD_READ_ACTION: &str = "pixel_room.world_read";
pub const PIXEL_ROOM_WORLD_WRITE_PART_ACTION: &str = "pixel_room.world_write_part";
pub const PIXEL_ROOM_WORLD_UPLOAD_ABORT_ACTION: &str = "pixel_room.world_upload_abort";
pub const PIXEL_ROOM_MAP_WRITE_PART_ACTION: &str = "pixel_room.map_write_part";
pub const PIXEL_ROOM_MAP_UPLOAD_ABORT_ACTION: &str = "pixel_room.map_upload_abort";
pub const PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION: &str = "pixel_room.world_presence_list";
pub const PIXEL_ROOM_WORLD_PRESENCE_UPDATE_ACTION: &str = "pixel_room.world_presence_update";
pub const PIXEL_ROOM_ASSET_UPLOAD_BEGIN_OPERATION: &str = "pixel_room.asset.upload.begin";
pub const PIXEL_ROOM_ASSET_UPLOAD_CHUNK_OPERATION: &str = "pixel_room.asset.upload.chunk";
pub const PIXEL_ROOM_ASSET_UPLOAD_COMMIT_OPERATION: &str = "pixel_room.asset.upload.commit";
pub const PIXEL_ROOM_ASSET_UPLOAD_ABORT_OPERATION: &str = "pixel_room.asset.upload.abort";
pub const PIXEL_ROOM_ASSET_DESCRIBE_OPERATION: &str = "pixel_room.asset.describe";
pub const PIXEL_ROOM_ASSET_READ_RANGE_OPERATION: &str = "pixel_room.asset.read_range";
pub const PIXEL_ROOM_ASSET_DELETE_OPERATION: &str = "pixel_room.asset.delete";
const REPLAY_TTL_MS: u64 = 24 * 60 * 60 * 1_000;

/// Server-authenticated caller context for every remotely executable workspace capability.
///
/// The fields stay private so dispatch callers must pass the complete context created from a
/// server session instead of assembling one from component arguments or the host identity.
/// Existing service stores continue to authorize through the opaque session binding.
pub struct RemoteCapabilitySession<'a> {
    established: &'a ServerSessionEstablished,
    content_profile: ServerContentProfile,
}

impl<'a> RemoteCapabilitySession<'a> {
    pub fn from_established(
        established: &'a ServerSessionEstablished,
        expected_workspace_id: &str,
        expected_session_id: &str,
    ) -> Result<Self, &'static str> {
        established
            .validate()
            .map_err(|_| "remote.authenticated_session_invalid")?;
        if established.workspace_id != expected_workspace_id
            || established.session_id != expected_session_id
        {
            return Err("remote.authenticated_session_binding_invalid");
        }
        Ok(Self { established, content_profile: ServerContentProfile::Standard })
    }

    pub(crate) fn with_content_profile(mut self, profile: ServerContentProfile) -> Self {
        self.content_profile = profile;
        self
    }

    #[must_use]
    pub fn workspace_id(&self) -> &str {
        &self.established.workspace_id
    }

    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.established.session_id
    }

    #[must_use]
    pub fn member_id(&self) -> &str {
        &self.established.member_id
    }

    #[cfg(test)]
    #[must_use]
    pub fn actor_person_id(&self) -> &str {
        &self.established.person_id
    }

    #[must_use]
    pub fn actor_device_id(&self) -> &str {
        &self.established.device_id
    }

    #[must_use]
    pub const fn policy_generation(&self) -> u64 {
        self.established.policy_generation
    }
}

pub struct RemoteCapabilityAdapterRegistry {
    conversation: PostgresConversationStore,
    forum: PostgresForumStore,
    pixel_room: PostgresPixelRoomStore,
    framework: Option<FrameworkOperation>,
    publication: Option<crate::personal_pixel_room::PublicationProvider>,
    appearance: Option<crate::server_pixel_room_appearance::AppearanceProvider>,
    shared_room: Option<map_adapter::SharedRoomHost>,
    native_server_send: Option<NativeServerConversationSend>,
    native_server_content_send:Option<NativeServerConversationContentSend>,
    native_server_file_send:Option<NativeServerConversationFileSend>,
    roster_projection: Option<ServerRosterProjection>,
    current_business_account: Option<CurrentBusinessAccountProjection>,
}

pub(crate) type CurrentBusinessAccountProjection = Arc<dyn Fn(&str, &str)
    -> Result<Option<String>, &'static str> + Send + Sync>;

pub(crate) type ServerRosterProjection = Arc<dyn Fn(&mut yichen_contracts::ServerConversationRosterPage)
    -> Result<(), &'static str> + Send + Sync>;

pub(crate) type NativeServerConversationSend = Arc<dyn Fn(&PostgresConversationStore,
    &ServerConversationMessageSendRequest,&IdempotencyContext,u64)
    -> Result<(yichen_contracts::ServerConversationMessageSendResult,IdempotencyResultOrigin),ServerConversationError> + Send + Sync>;
pub(crate) type NativeServerConversationContentSend=Arc<dyn Fn(&PostgresConversationStore,
    &yichen_contracts::ServerConversationContentMessageSendRequestV1,&IdempotencyContext,u64)
    ->Result<(yichen_contracts::ServerConversationContentMessageSendResultV1,IdempotencyResultOrigin),ServerConversationError>+Send+Sync>;
pub(crate) type NativeServerConversationFileSend=Arc<dyn Fn(&PostgresConversationStore,
    &yichen_contracts::ServerConversationFileMessageSendRequestV1,&IdempotencyContext,u64)
    ->Result<(yichen_contracts::ServerConversationFileMessageSendResultV1,IdempotencyResultOrigin),ServerConversationError>+Send+Sync>;

pub(crate) type FrameworkOperation =
    Arc<dyn Fn(&str, serde_json::Value) -> Result<serde_json::Value, &'static str> + Send + Sync>;

impl RemoteCapabilityAdapterRegistry {
    pub(crate) fn with_direct_ai_availability(mut self,check:Arc<dyn Fn(&yichen_server::DirectAiTarget)->yichen_server::DirectAiReadiness+Send+Sync>)->Self {
        self.conversation=self.conversation.with_direct_ai_availability(check);self
    }
    pub(crate) fn conversation_media_authorization(&self,session:&RemoteCapabilitySession<'_>,page:&WorkspacePageDeclaration,
        binding:&yichen_contracts::ConversationMediaTransferBindingV1,now:u64)->Result<yichen_server::NativeConversationMediaAuthorization,&'static str> {
        let guest_upload=matches!(binding,yichen_contracts::ConversationMediaTransferBindingV1::Upload {binding}
            if matches!(binding.publication,yichen_contracts::ConversationMediaPublicationV1::GuestReply {..}));
        let action=if guest_upload {yichen_contracts::CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION} else {match (binding.file_ref().is_some(),binding.is_upload()) {
            (true,true)=>yichen_contracts::CONVERSATION_FILE_PREPARE_ACTION,
            (true,false)=>yichen_contracts::CONVERSATION_FILE_CAPABILITIES_ACTION,
            (false,true)=>yichen_contracts::CONVERSATION_CONTENT_PREPARE_ACTION,
            (false,false)=>yichen_contracts::CONVERSATION_CONTENT_CAPABILITIES_ACTION,
        }};
        if !session.content_profile.permits_capability(SERVER_CONVERSATION_CONTENT_ID,action){return Err("remote.capability_forbidden");}
        let request=WorkspaceRemoteCapabilityInvokeRequest {workspace_id:session.workspace_id().into(),content_id:SERVER_CONVERSATION_CONTENT_ID.into(),
            action:action.into(),effect:if binding.is_upload(){RemoteRequestEffect::Mutation}else{RemoteRequestEffect::ReadOnly},
            arguments:json!({}),idempotency_key:None};
        authorize_content(&request,session,page)?;
        self.conversation.authorize_server_media(&conversation_session(session),binding,now).map_err(map_conversation_error)
    }
    pub(crate) fn register_conversation_media_snapshot(&self,authority:&yichen_server::NativeConversationMediaAuthorization,
        receipt:&yichen_contracts::TransferCommitReceipt,now:u64)->Result<(),&'static str> {
        self.conversation.register_media_snapshot(authority,receipt,now).map_err(map_conversation_error)
    }
    #[must_use]
    pub fn new(
        forum: PostgresForumStore,
        conversation: PostgresConversationStore,
        pixel_room: PostgresPixelRoomStore,
    ) -> Self {
        Self {
            conversation,
            forum,
            pixel_room: pixel_room.with_snapshot_workspace_liveness(),
            framework: None,
            publication: None,
            appearance: None,
            shared_room: None,
            native_server_send: None,
            native_server_content_send:None,
            native_server_file_send:None,
            roster_projection: None,
            current_business_account: None,
        }
    }

    pub(crate) fn with_framework(mut self, operation: FrameworkOperation) -> Self {
        self.framework = Some(operation);
        self
    }

    pub(crate) fn with_native_server_send(mut self,send:NativeServerConversationSend) -> Self {
        self.native_server_send=Some(send);
        self
    }
    pub(crate) fn with_native_server_content_send(mut self,send:NativeServerConversationContentSend)->Self {
        self.native_server_content_send=Some(send);self
    }
    pub(crate) fn with_native_server_file_send(mut self,send:NativeServerConversationFileSend)->Self {
        self.native_server_file_send=Some(send);self
    }

    pub(crate) fn with_roster_projection(mut self,projection:ServerRosterProjection) -> Self {
        self.roster_projection=Some(projection);
        self
    }

    pub(crate) fn with_current_business_account(mut self, projection: CurrentBusinessAccountProjection) -> Self {
        self.current_business_account = Some(projection);
        self
    }

    pub(crate) fn with_pixel_room_publication(
        mut self,
        provider: crate::personal_pixel_room::PublicationProvider,
    ) -> Self {
        let current = Arc::clone(&provider);
        self.pixel_room = self
            .pixel_room
            .with_owner_beichen_position_provider(Arc::new(move |owner| {
                Ok(current(owner)?.world.clone())
            }));
        self.publication = Some(provider);
        self
    }

    fn published_room(
        &self,
        session: &RemoteCapabilitySession<'_>,
        now_unix_ms: u64,
    ) -> Result<
        (
            yichen_server::ServerPixelRoomPublicationBinding,
            Arc<crate::personal_pixel_room::PublishedRoomSnapshot>,
        ),
        &'static str,
    > {
        let now_unix_ms = if self.shared_room.is_some() {
            self.initialize_shared_room(session)?;
            crate::ipc::unix_time_ms()?
        } else {
            now_unix_ms
        };
        let binding = self
            .pixel_room
            .published_world_binding(&pixel_room_session(session), now_unix_ms)
            .map_err(map_pixel_room_error)?;
        let provider = self
            .publication
            .as_ref()
            .ok_or("pixel_room.published_source_unavailable")?;
        if let Some(host) = &self.shared_room { host.check_current_source()?; }
        let source = provider(binding.owner_person_id())?;
        if let Some(host) = &self.shared_room { host.check_current_source()?; }
        Ok((binding, source))
    }

    #[must_use]
    pub fn into_forum_store(self) -> PostgresForumStore {
        self.forum
    }

    #[must_use]
    pub fn supports_content(&self, content_id: &str) -> bool {
        remote_content_has_adapter(content_id)
    }

    #[must_use]
    pub fn granted_capabilities(
        &self,
        page: &WorkspacePageDeclaration,
        role_kind: ServerRoleKind,
    ) -> Vec<String> {
        remote_granted_capabilities(page, role_kind)
    }

    #[must_use]
    pub fn negotiate_capabilities(
        &self,
        page: &WorkspacePageDeclaration,
        role_kind: ServerRoleKind,
        requested: &[String],
    ) -> Vec<String> {
        negotiate_supported_capabilities(self.granted_capabilities(page, role_kind), requested)
    }

    pub fn required_capability(
        &self,
        request: &WorkspaceRemoteCapabilityInvokeRequest,
    ) -> Result<&'static str, &'static str> {
        if !self.supports_content(&request.content_id) {
            return Err("remote.capability_adapter_unavailable");
        }
        remote_required_capability(request)
    }

    pub fn required_pixel_room_resource_capability(
        &self,
        operation: &str,
    ) -> Result<&'static str, &'static str> {
        remote_pixel_room_resource_required_capability(operation)
    }

    pub fn invoke_pixel_room_resource(
        &self,
        operation: &str,
        arguments: &serde_json::Value,
        idempotency: Option<&IdempotencyContext>,
        session: RemoteCapabilitySession<'_>,
        page: &WorkspacePageDeclaration,
        now_unix_ms: u64,
    ) -> Result<(serde_json::Value, Option<IdempotencyResultOrigin>), &'static str> {
        if session.content_profile.is_mobile() && !session.content_profile.permits_resource(SERVER_PIXEL_ROOM_CONTENT_ID, operation,
            remote_pixel_room_resource_effect(operation)?) {
            return Err("remote.resource_forbidden");
        }
        if page.kind != WorkspaceEntryKind::Server
            || page.workspace_id != session.workspace_id()
            || !page_exposes_content(page, SERVER_PIXEL_ROOM_CONTENT_ID)
        {
            return Err("remote.capability_forbidden");
        }
        if crate::server_pixel_room_appearance::is_read(operation)
            || crate::server_pixel_room_appearance::is_write(operation)
        {
            return self.invoke_appearance_resource(
                operation,
                arguments,
                idempotency,
                &session,
                now_unix_ms,
            );
        }
        if !matches!(
            operation,
            PIXEL_ROOM_ASSET_DESCRIBE_OPERATION | PIXEL_ROOM_ASSET_READ_RANGE_OPERATION
        ) {
            return Err("pixel_room.published_projection_read_only");
        }
        if idempotency.is_some() {
            return Err("remote.idempotency_unexpected");
        }
        let (binding, source) = self.published_room(&session, now_unix_ms)?;
        match operation {
            PIXEL_ROOM_ASSET_DESCRIBE_OPERATION => {
                let arguments =
                    serde_json::from_value::<PixelRoomAssetDescribeArguments>(arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let asset =
                    source.describe_asset(&arguments.asset_id, binding.owner_member_id())?;
                Ok((json!({"asset": asset}), None))
            }
            PIXEL_ROOM_ASSET_READ_RANGE_OPERATION => {
                let arguments =
                    serde_json::from_value::<PixelRoomAssetReadRangeArguments>(arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let range = source.read_asset(
                    &arguments.asset_id,
                    arguments.byte_offset,
                    arguments.max_bytes,
                )?;
                Ok((json!({"range": range}), None))
            }
            _ => Err("remote.unsupported_operation"),
        }
    }

    pub fn invoke(
        &self,
        request: &WorkspaceRemoteCapabilityInvokeRequest,
        idempotency: Option<&IdempotencyContext>,
        session: RemoteCapabilitySession<'_>,
        page: &WorkspacePageDeclaration,
        now_unix_ms: u64,
    ) -> Result<
        (
            WorkspaceRemoteCapabilityInvokeResult,
            Option<IdempotencyResultOrigin>,
        ),
        &'static str,
    > {
        self.invoke_from_origin(
            request,
            idempotency,
            session,
            page,
            now_unix_ms,
            ConversationExecutionOrigin::Remote,
        )
    }

    pub(crate) fn invoke_local_host(
        &self,
        request: &WorkspaceRemoteCapabilityInvokeRequest,
        idempotency: Option<&IdempotencyContext>,
        session: RemoteCapabilitySession<'_>,
        page: &WorkspacePageDeclaration,
        now_unix_ms: u64,
    ) -> Result<
        (
            WorkspaceRemoteCapabilityInvokeResult,
            Option<IdempotencyResultOrigin>,
        ),
        &'static str,
    > {
        self.invoke_from_origin(
            request,
            idempotency,
            session,
            page,
            now_unix_ms,
            ConversationExecutionOrigin::LocalHost,
        )
    }

    fn invoke_from_origin(
        &self,
        request: &WorkspaceRemoteCapabilityInvokeRequest,
        idempotency: Option<&IdempotencyContext>,
        session: RemoteCapabilitySession<'_>,
        page: &WorkspacePageDeclaration,
        now_unix_ms: u64,
        origin: ConversationExecutionOrigin,
    ) -> Result<
        (
            WorkspaceRemoteCapabilityInvokeResult,
            Option<IdempotencyResultOrigin>,
        ),
        &'static str,
    > {
        request
            .validate()
            .map_err(|_| "remote.capability_request_invalid")?;
        if !session.content_profile.permits_capability(&request.content_id, &request.action) {
            return Err("remote.capability_forbidden");
        }
        reject_pixel_room_resource_from_capability(request)?;
        if request.content_id == SERVER_PIXEL_ROOM_CONTENT_ID
            && request.action == PIXEL_ROOM_CONTENT_MODERATE_ACTION
            && origin != ConversationExecutionOrigin::LocalHost
        {
            return Err("remote.local_owner_required");
        }
        if request.content_id == SERVER_CONVERSATION_CONTENT_ID {
            group_adapter::authorize_origin(&request.action, origin)?;
            authorize_guest_ai_origin(&request.action, origin)?;
        }
        authorize_content(request, &session, page)?;
        reject_retired_pixel_room_write(request)?;
        if request.effect == RemoteRequestEffect::Mutation {
            let idempotency = idempotency.ok_or("remote.idempotency_required")?;
            if request.idempotency_key.as_deref() != Some(idempotency.key.as_str()) {
                return Err("remote.idempotency_binding_invalid");
            }
        } else {
            if request.idempotency_key.is_some() || idempotency.is_some() {
                return Err("remote.idempotency_unexpected");
            }
        }
        self.execute(request, idempotency, &session, now_unix_ms, origin)
    }

    fn execute(
        &self,
        request: &WorkspaceRemoteCapabilityInvokeRequest,
        idempotency: Option<&IdempotencyContext>,
        session: &RemoteCapabilitySession<'_>,
        now_unix_ms: u64,
        execution_origin: ConversationExecutionOrigin,
    ) -> Result<
        (
            WorkspaceRemoteCapabilityInvokeResult,
            Option<IdempotencyResultOrigin>,
        ),
        &'static str,
    > {
        if let Some(result)=self.execute_guest_media(request,idempotency,session,now_unix_ms)? {return Ok(result);}
        if let Some(result)=self.execute_content(request,idempotency,session,now_unix_ms,execution_origin)? {
            validate_explicit_server_result(session, request, &result.0)?;
            return Ok(result);
        }
        if let Some(result)=self.execute_files(request,idempotency,session,now_unix_ms,execution_origin)? {
            validate_explicit_server_result(session, request, &result.0)?;
            return Ok(result);
        }
        let (data, origin) = match (request.content_id.as_str(), request.action.as_str()) {
            (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_GUEST_AI_REGISTER_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let arguments: ServerConversationGuestAiRegisterRequest =
                    serde_json::from_value(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let (result, origin) = self
                    .conversation
                    .register_guest_ai_idempotent(
                        &conversation_session(session),
                        &arguments,
                        now_unix_ms,
                        idempotency,
                        now_unix_ms
                            .checked_add(REPLAY_TTL_MS)
                            .ok_or("remote.idempotency_invalid")?,
                    )
                    .map_err(map_conversation_error)?;
                result
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (
                    serde_json::to_value(result)
                        .map_err(|_| "remote.capability_response_invalid")?,
                    Some(origin),
                )
            }
            (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_GUEST_AI_DIRECTORY_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                let arguments: ServerConversationGuestAiDirectoryRequest =
                    serde_json::from_value(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let result = if execution_origin == ConversationExecutionOrigin::LocalHost {
                    self.conversation.guest_ai_directory_for_local_host(
                        &conversation_session(session),
                        &arguments,
                        now_unix_ms,
                    )
                } else {
                    self.conversation.guest_ai_directory(
                        &conversation_session(session),
                        &arguments,
                        now_unix_ms,
                    )
                }
                .map_err(map_conversation_error)?;
                result
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (
                    serde_json::to_value(result)
                        .map_err(|_| "remote.capability_response_invalid")?,
                    None,
                )
            }
            (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_GUEST_AI_PULL_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                let arguments: ServerConversationGuestAiPullRequest =
                    serde_json::from_value(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let result = self
                    .conversation
                    .guest_ai_pull(&conversation_session(session), &arguments, now_unix_ms)
                    .map_err(map_conversation_error)?;
                result
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (
                    serde_json::to_value(result)
                        .map_err(|_| "remote.capability_response_invalid")?,
                    None,
                )
            }
            (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_GUEST_AI_ACK_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let arguments: ServerConversationGuestAiAckRequest =
                    serde_json::from_value(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let (result, origin) = self
                    .conversation
                    .acknowledge_guest_ai_idempotent(
                        &conversation_session(session),
                        &arguments,
                        now_unix_ms,
                        idempotency,
                        now_unix_ms
                            .checked_add(REPLAY_TTL_MS)
                            .ok_or("remote.idempotency_invalid")?,
                    )
                    .map_err(map_conversation_error)?;
                result
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (
                    serde_json::to_value(result)
                        .map_err(|_| "remote.capability_response_invalid")?,
                    Some(origin),
                )
            }
            (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_GUEST_AI_PUBLISH_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let arguments: ServerConversationGuestAiPublishRequest =
                    serde_json::from_value(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let (result, origin) = self
                    .conversation
                    .publish_guest_ai_idempotent(
                        &conversation_session(session),
                        &arguments,
                        now_unix_ms,
                        idempotency,
                        now_unix_ms
                            .checked_add(REPLAY_TTL_MS)
                            .ok_or("remote.idempotency_invalid")?,
                    )
                    .map_err(map_conversation_error)?;
                result
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (
                    serde_json::to_value(result)
                        .map_err(|_| "remote.capability_response_invalid")?,
                    Some(origin),
                )
            }
            (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_GUEST_AI_STATUS_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let arguments: ServerConversationGuestAiStatusRequest =
                    serde_json::from_value(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let (result, origin) = self
                    .conversation
                    .update_guest_ai_status_idempotent(
                        &conversation_session(session),
                        &arguments,
                        now_unix_ms,
                        idempotency,
                        now_unix_ms
                            .checked_add(REPLAY_TTL_MS)
                            .ok_or("remote.idempotency_invalid")?,
                    )
                    .map_err(map_conversation_error)?;
                result
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (
                    serde_json::to_value(result)
                        .map_err(|_| "remote.capability_response_invalid")?,
                    Some(origin),
                )
            }
            (SERVER_CONVERSATION_CONTENT_ID, action) if group_adapter::is_group_action(action) => {
                self.execute_group_action(
                    request,
                    idempotency,
                    session,
                    now_unix_ms,
                    execution_origin,
                )?
            }
            (SERVER_CONVERSATION_CONTENT_ID, "conversation.framework_profile") => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Arguments {
                    #[serde(default)]
                    known_revision: Option<u64>,
                }
                let arguments: Arguments = serde_json::from_value(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                (
                    self.conversation
                        .framework_public_profile(session.workspace_id(), arguments.known_revision)
                        .map_err(map_conversation_error)?,
                    None,
                )
            }
            (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_ROSTER_ACTION) => {
                require_effect(request.effect,RemoteRequestEffect::ReadOnly)?;
                let arguments: ConversationRosterArguments = serde_json::from_value(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                let roster_request = yichen_contracts::ServerConversationRosterRequest {
                    session:conversation_session(session),after_actor_id:arguments.after_actor_id,
                    limit:arguments.limit,now_unix_ms,
                };
                let mut page = if roster_owner_history_allowed(execution_origin,self.native_server_send.is_some()) {
                    self.conversation.roster_for_local_host(&roster_request)
                } else {self.conversation.roster(&roster_request)}.map_err(map_conversation_error)?;
                if let Some(project)=&self.roster_projection {project(&mut page)?;}
                (bounded_conversation_roster_data(request,page)?,None)
            }
            (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_DIRECTORY_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                let arguments = serde_json::from_value::<ConversationDirectoryArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                let mut page = self
                    .conversation
                    .directory(&ServerConversationDirectoryRequest {
                        session: conversation_session(session),
                        after_member_id: arguments.after_member_id,
                        limit: arguments.limit,
                        now_unix_ms,
                    })
                    .map_err(map_conversation_error)?;
                for member in &mut page.members {
                    session.content_profile.project_presence(&mut member.presence);
                }
                page.validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                let current_business_account_id = directory_current_business_account(
                    self.current_business_account.as_ref(), session)?;
                (bounded_conversation_directory_data(request, page, current_business_account_id.as_deref())?, None)
            }
            (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_THREADS_LIST_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                let arguments = serde_json::from_value::<ConversationThreadsListArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                let page = self
                    .conversation
                    .list_threads(&ServerConversationThreadListRequest {
                        session: conversation_session(session),
                        snapshot_workspace_event_sequence: arguments
                            .snapshot_workspace_event_sequence,
                        before_workspace_event_sequence: arguments.before_workspace_event_sequence,
                        before_thread_id: arguments.before_thread_id,
                        limit: arguments.limit,
                        now_unix_ms,
                    })
                    .map_err(map_conversation_error)?;
                page.validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (bounded_conversation_thread_data(request, page)?, None)
            }
            (SERVER_CONVERSATION_CONTENT_ID, "conversation.live_poll") => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct LiveArguments {
                    thread_id: String,
                    epoch: String,
                }
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                let args: LiveArguments = serde_json::from_value(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                let result = self
                    .conversation
                    .live_poll(
                        &conversation_session(session),
                        &args.thread_id,
                        &args.epoch,
                        now_unix_ms,
                    )
                    .map_err(map_conversation_error)?;
                let activity = self
                    .framework
                    .as_ref()
                    .and_then(|operation| {
                        operation(
                            "framework.activity_snapshot",
                            json!({"workspace_id":session.workspace_id()}),
                        )
                        .ok()
                    })
                    .unwrap_or(serde_json::Value::Null);
                (
                    serde_json::json!({"projection":result,"activity":activity}),
                    None,
                )
            }
            (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_MESSAGE_RECEIPT_ACTION) => {
                (self.message_receipt(request, session, now_unix_ms)?, None)
            }
            (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_MESSAGES_LIST_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                let arguments = serde_json::from_value::<ConversationMessagesListArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                let mut page = self
                    .conversation
                    .messages(&ServerConversationMessagesRequest {
                        session: conversation_session(session),
                        thread_id: arguments.thread_id.clone(),
                        before_thread_sequence: arguments.before_thread_sequence,
                        limit: if arguments.run_cursor.is_some() {
                            1
                        } else {
                            arguments.limit
                        },
                        now_unix_ms,
                    })
                    .map_err(map_conversation_error)?;
                page.validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                let request_ids = arguments.run_request_ids.unwrap_or_else(|| {
                    page.messages
                        .iter()
                        .map(|message| message.message_id.clone())
                        .collect()
                });
                let reserve_bytes = if arguments.run_cursor.is_some() {
                    0
                } else {
                    page.messages
                        .last()
                        .and_then(|message| serde_json::to_vec(message).ok())
                        .map_or(0, |bytes| bytes.len())
                };
                if arguments.run_cursor.is_some() {
                    page.messages.clear();
                    page.next_before_thread_sequence = None;
                }
                let observed = if let Some(operation) = &self.framework {
                    operation("framework.runs.observe", json!({
                        "workspace_id": session.workspace_id(), "account_id": session.member_id(),
                        "conversation_id": arguments.thread_id, "transport": "server",
                        "include_runs": arguments.before_thread_sequence.is_none(),
                        "request_ids": request_ids, "run_cursor": arguments.run_cursor,
                        "reserve_bytes": reserve_bytes,
                        "message_ids": page.messages.iter().map(|message| &message.message_id).collect::<Vec<_>>(),
                    })).unwrap_or_else(|code| json!({"framework_state_error": code}))
                } else {
                    json!({"framework_state_error": "remote.capability_operation_unsupported"})
                };
                let result = bounded_framework_conversation_message_result(
                    request,
                    FrameworkMessagePage::Legacy(page),
                    observed,
                )?;
                validate_explicit_server_result(session, request, &result)?;
                return Ok((result, None));
            }
            (
                SERVER_CONVERSATION_CONTENT_ID,
                "conversation.framework_respond" | "conversation.framework_cancel",
            ) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let mut arguments = request.arguments.clone();
                let thread_id = arguments
                    .as_object_mut()
                    .and_then(|fields| fields.remove("thread_id"))
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .ok_or("remote.capability_arguments_invalid")?;
                // The same first-party store proves current thread visibility and membership.
                self.conversation
                    .messages(&ServerConversationMessagesRequest {
                        session: conversation_session(session),
                        thread_id: thread_id.clone(),
                        before_thread_sequence: None,
                        limit: 1,
                        now_unix_ms,
                    })
                    .map_err(map_conversation_error)?;
                let (operation, payload) = crate::framework_connector::run_mutation_payload(
                    session.workspace_id(),
                    session.member_id(),
                    &thread_id,
                    "server",
                    &request.action,
                    arguments,
                    request.idempotency_key.as_deref(),
                )?;
                let result = self
                    .framework
                    .as_ref()
                    .ok_or("remote.capability_operation_unsupported")?(
                    operation, payload
                )?;
                (result, Some(IdempotencyResultOrigin::Executed))
            }
            (SERVER_CONVERSATION_CONTENT_ID, "conversation.session_list") => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                let args = serde_json::from_value::<yichen_contracts::ConversationSessionListRequestV1>(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                let result = self.conversation.server_session_list(&conversation_session(session), &args, now_unix_ms)
                    .map_err(map_conversation_error)?;
                (managed_server_session_result(session, request, &result)?, None)
            }
            (SERVER_CONVERSATION_CONTENT_ID, "conversation.session_create") => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let args = serde_json::from_value::<yichen_contracts::ConversationSessionCreateRequestV1>(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                require_mutation_binding(&args.mutation_id, idempotency.ok_or("remote.idempotency_required")?)?;
                let result = self.conversation.server_session_create(&conversation_session(session), &args, now_unix_ms).map_err(map_conversation_error)?;
                (managed_server_session_result(session, request, &result.receipt)?, Some(result.origin))
            }
            (SERVER_CONVERSATION_CONTENT_ID, "conversation.session_rename") => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let args = serde_json::from_value::<yichen_contracts::ConversationSessionRenameRequestV1>(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                require_mutation_binding(&args.mutation_id, idempotency.ok_or("remote.idempotency_required")?)?;
                let result = self.conversation.server_session_rename(&conversation_session(session), &args, now_unix_ms).map_err(map_conversation_error)?;
                (managed_server_session_result(session, request, &result.receipt)?, Some(result.origin))
            }
            (SERVER_CONVERSATION_CONTENT_ID, "conversation.session_close") => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let args = serde_json::from_value::<yichen_contracts::ConversationSessionCloseRequestV1>(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                require_mutation_binding(&args.mutation_id, idempotency.ok_or("remote.idempotency_required")?)?;
                let result = self.conversation.server_session_close(&conversation_session(session), &args, now_unix_ms).map_err(map_conversation_error)?;
                (managed_server_session_result(session, request, &result.receipt)?, Some(result.origin))
            }
            (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_MESSAGE_SEND_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                let arguments = serde_json::from_value::<ConversationMessageSendArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let replay_expires_at_unix_ms = now_unix_ms
                    .checked_add(REPLAY_TTL_MS)
                    .ok_or("remote.idempotency_invalid")?;
                let send = ServerConversationMessageSendRequest {
                            session: conversation_session(session),
                            mutation_id: arguments.mutation_id,
                            target: arguments.target,
                            reply_to_message_id: arguments.reply_to_message_id,
                            body_text: arguments.body_text,
                            created_at_unix_ms: now_unix_ms,
                        };
                let (result, origin) = if execution_origin==ConversationExecutionOrigin::LocalHost
                    && let Some(native_send)=&self.native_server_send {
                    native_send(&self.conversation,&send,idempotency,replay_expires_at_unix_ms)
                } else {self.conversation.send_idempotent(&send,idempotency,replay_expires_at_unix_ms)}
                .map_err(map_conversation_error)?;
                result
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (json!({"result": result}), Some(origin))
            }
            (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_READ_UPDATE_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                let arguments = serde_json::from_value::<ConversationReadUpdateArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let replay_expires_at_unix_ms = now_unix_ms
                    .checked_add(REPLAY_TTL_MS)
                    .ok_or("remote.idempotency_invalid")?;
                let (result, origin) = self
                    .conversation
                    .mark_read_idempotent(
                        &ServerConversationReadRequest {
                            session: conversation_session(session),
                            mutation_id: arguments.mutation_id,
                            thread_id: arguments.thread_id,
                            last_read_thread_sequence: arguments.last_read_thread_sequence,
                            updated_at_unix_ms: now_unix_ms,
                        },
                        idempotency,
                        replay_expires_at_unix_ms,
                    )
                    .map_err(map_conversation_error)?;
                result
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (json!({"result": result}), Some(origin))
            }
            (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_PRESENCE_UPDATE_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                let arguments = serde_json::from_value::<ConversationPresenceUpdateArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                if !session.content_profile.permits_presence(&arguments.presence) {
                    return Err("remote.capability_forbidden");
                }
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let replay_expires_at_unix_ms = now_unix_ms
                    .checked_add(REPLAY_TTL_MS)
                    .ok_or("remote.idempotency_invalid")?;
                let (mut result, origin) = self
                    .conversation
                    .update_presence_idempotent(
                        &ServerConversationPresenceUpdateRequest {
                            session: conversation_session(session),
                            mutation_id: arguments.mutation_id,
                            presence: arguments.presence,
                            updated_at_unix_ms: now_unix_ms,
                        },
                        idempotency,
                        replay_expires_at_unix_ms,
                    )
                    .map_err(map_conversation_error)?;
                session.content_profile.project_presence(&mut result.presence);
                result
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (json!({"result": result}), Some(origin))
            }
            (SERVER_CONVERSATION_CONTENT_ID, _) => {
                return Err("remote.capability_operation_unsupported");
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_WORLD_READ_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                let arguments = serde_json::from_value::<PixelRoomWorldReadArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                let (binding, source) = self.published_room(session, now_unix_ms)?;
                let mut range = source
                    .world
                    .read_range(
                        &ServerPixelRoomWorldReadRequest {
                            session: pixel_room_session(session),
                            channel: arguments.channel,
                            byte_offset: arguments.byte_offset,
                            max_bytes: arguments.max_bytes,
                            expected_revision: arguments.expected_revision,
                            expected_source_revision: arguments.expected_source_revision,
                            now_unix_ms,
                        },
                        &binding,
                    )
                    .map_err(map_pixel_room_error)?;
                range.map_write_binding = self.map_write_binding(&binding)?;
                (json!({"range":range}), None)
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_MAP_WRITE_PART_ACTION | PIXEL_ROOM_MAP_UPLOAD_ABORT_ACTION) => {
                self.invoke_map_mutation(request, idempotency, session)?
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_WORLD_WRITE_PART_ACTION) => {
                return Err("pixel_room.published_projection_read_only");
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                serde_json::from_value::<EmptyArguments>(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                let (binding, source) = self.published_room(session, now_unix_ms)?;
                let mut snapshot = self
                    .pixel_room
                    .published_world_presences(
                        &ServerPixelRoomPresenceListRequest {
                            session: pixel_room_session(session),
                            now_unix_ms,
                        },
                        &source.world,
                    )
                    .map_err(map_pixel_room_error)?;
                snapshot.server_utc_offset_minutes =
                    Some((chrono::Local::now().offset().local_minus_utc() / 60) as i16);
                self.enrich_appearance_versions(&mut snapshot, session, &binding, now_unix_ms);
                let mut data=json!({"snapshot": snapshot});
                if let Some(projection)=self.personal_pixel_projection(session,now_unix_ms)? {data["personal_sources"]=projection;}
                (data, None)
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_WORLD_UPLOAD_ABORT_ACTION) => {
                return Err("pixel_room.published_projection_read_only");
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_WORLD_PRESENCE_UPDATE_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                let arguments = serde_json::from_value::<PixelRoomWorldPresenceUpdateArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let (_, source) = self.published_room(session, now_unix_ms)?;
                let (result, origin) = self
                    .pixel_room
                    .published_world_update_presence_idempotent(
                        &ServerPixelRoomWorldPresenceUpdateRequest {
                            session: pixel_room_session(session),
                            mutation_id: arguments.mutation_id,
                            actor_kind: arguments.actor_kind,
                            beichen_placement_intent: arguments.beichen_placement_intent,
                            view_id: arguments.view_id,
                            presence: arguments.presence,
                            updated_at_unix_ms: now_unix_ms,
                        },
                        idempotency,
                        now_unix_ms
                            .checked_add(REPLAY_TTL_MS)
                            .ok_or("remote.idempotency_invalid")?,
                        &source.world,
                    )
                    .map_err(map_pixel_room_error)?;
                (json!({"result": result}), Some(origin))
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_SNAPSHOT_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                serde_json::from_value::<EmptyArguments>(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                let snapshot = self
                    .pixel_room
                    .snapshot(&ServerPixelRoomSnapshotRequest {
                        session: pixel_room_session(session),
                        now_unix_ms,
                    })
                    .map_err(map_pixel_room_error)?;
                snapshot
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (json!({"snapshot": snapshot}), None)
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_DOCUMENT_GET_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                serde_json::from_value::<EmptyArguments>(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                let view = self
                    .pixel_room
                    .document(&ServerPixelRoomDocumentGetRequest {
                        session: pixel_room_session(session),
                        now_unix_ms,
                    })
                    .map_err(map_pixel_room_error)?;
                view.validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (
                    json!({
                        "document_record": view.document_record,
                        "permissions": view.permissions,
                        "current_member_id": view.current_member_id,
                    }),
                    None,
                )
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_CONTENTS_LIST_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                let arguments = serde_json::from_value::<PixelRoomContentsListArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                let contents_page = self
                    .pixel_room
                    .contents(&ServerPixelRoomContentsListRequest {
                        session: pixel_room_session(session),
                        after_content_id: arguments.after_content_id,
                        limit: arguments.limit,
                        now_unix_ms,
                    })
                    .map_err(map_pixel_room_error)?;
                contents_page
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (json!({"contents_page": contents_page}), None)
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_PRESENCE_LIST_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                serde_json::from_value::<EmptyArguments>(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                let presence_page = self
                    .pixel_room
                    .presences(&ServerPixelRoomPresenceListRequest {
                        session: pixel_room_session(session),
                        now_unix_ms,
                    })
                    .map_err(map_pixel_room_error)?;
                presence_page
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (
                    json!({
                        "presences": presence_page.presences,
                        "current_member_id": presence_page.current_member_id,
                    }),
                    None,
                )
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_DOCUMENT_UPDATE_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                let arguments = serde_json::from_value::<PixelRoomDocumentUpdateArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let replay_expires_at_unix_ms = now_unix_ms
                    .checked_add(REPLAY_TTL_MS)
                    .ok_or("remote.idempotency_invalid")?;
                let (result, origin) = self
                    .pixel_room
                    .update_document_idempotent(
                        &ServerPixelRoomDocumentUpdateRequest {
                            session: pixel_room_session(session),
                            mutation_id: arguments.mutation_id,
                            expected_revision: arguments.expected_revision,
                            document: arguments.document,
                            updated_at_unix_ms: now_unix_ms,
                        },
                        idempotency,
                        replay_expires_at_unix_ms,
                    )
                    .map_err(map_pixel_room_error)?;
                result
                    .document
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                if result.sequence == 0 {
                    return Err("remote.capability_response_invalid");
                }
                (json!({"result": result}), Some(origin))
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_CONTENT_UPSERT_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                let arguments = serde_json::from_value::<PixelRoomContentUpsertArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let replay_expires_at_unix_ms = now_unix_ms
                    .checked_add(REPLAY_TTL_MS)
                    .ok_or("remote.idempotency_invalid")?;
                let (result, origin) = self
                    .pixel_room
                    .upsert_content_idempotent(
                        &ServerPixelRoomContentUpsertRequest {
                            session: pixel_room_session(session),
                            mutation_id: arguments.mutation_id,
                            furniture_instance_id: arguments.furniture_instance_id,
                            expected_revision: arguments.expected_revision,
                            payload: arguments.payload,
                            updated_at_unix_ms: now_unix_ms,
                        },
                        idempotency,
                        replay_expires_at_unix_ms,
                    )
                    .map_err(map_pixel_room_error)?;
                result
                    .content
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (json!({"result": result}), Some(origin))
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_CONTENT_DELETE_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                let arguments = serde_json::from_value::<PixelRoomContentDeleteArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let replay_expires_at_unix_ms = now_unix_ms
                    .checked_add(REPLAY_TTL_MS)
                    .ok_or("remote.idempotency_invalid")?;
                let (result, origin) = self
                    .pixel_room
                    .delete_content_idempotent(
                        &ServerPixelRoomContentDeleteRequest {
                            session: pixel_room_session(session),
                            mutation_id: arguments.mutation_id,
                            content_id: arguments.content_id,
                            expected_revision: arguments.expected_revision,
                            updated_at_unix_ms: now_unix_ms,
                        },
                        idempotency,
                        replay_expires_at_unix_ms,
                    )
                    .map_err(map_pixel_room_error)?;
                result
                    .content
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (json!({"result": result}), Some(origin))
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_READ_UPDATE_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                let arguments = serde_json::from_value::<PixelRoomReadUpdateArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let replay_expires_at_unix_ms = now_unix_ms
                    .checked_add(REPLAY_TTL_MS)
                    .ok_or("remote.idempotency_invalid")?;
                let (result, origin) = self
                    .pixel_room
                    .update_read_idempotent(
                        &ServerPixelRoomReadUpdateRequest {
                            session: pixel_room_session(session),
                            mutation_id: arguments.mutation_id,
                            content_id: arguments.content_id,
                            content_revision: arguments.content_revision,
                            updated_at_unix_ms: now_unix_ms,
                        },
                        idempotency,
                        replay_expires_at_unix_ms,
                    )
                    .map_err(map_pixel_room_error)?;
                (json!({"result": result}), Some(origin))
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_PRESENCE_UPDATE_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                let arguments = serde_json::from_value::<PixelRoomPresenceUpdateArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let replay_expires_at_unix_ms = now_unix_ms
                    .checked_add(REPLAY_TTL_MS)
                    .ok_or("remote.idempotency_invalid")?;
                let (result, origin) = self
                    .pixel_room
                    .update_presence_idempotent(
                        &ServerPixelRoomPresenceUpdateRequest {
                            session: pixel_room_session(session),
                            mutation_id: arguments.mutation_id,
                            presence: arguments.presence,
                            updated_at_unix_ms: now_unix_ms,
                        },
                        idempotency,
                        replay_expires_at_unix_ms,
                    )
                    .map_err(map_pixel_room_error)?;
                if let Some(presence) = &result.presence {
                    presence
                        .validate()
                        .map_err(|_| "remote.capability_response_invalid")?;
                }
                (json!({"result": result}), Some(origin))
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_CONTENT_MODERATE_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                let arguments = serde_json::from_value::<PixelRoomContentModerateArguments>(
                    request.arguments.clone(),
                )
                .map_err(|_| "remote.capability_arguments_invalid")?;
                require_mutation_binding(&arguments.mutation_id, idempotency)?;
                let replay_expires_at_unix_ms = now_unix_ms
                    .checked_add(REPLAY_TTL_MS)
                    .ok_or("remote.idempotency_invalid")?;
                let (result, origin) = self
                    .pixel_room
                    .moderate_content_idempotent(
                        &ServerPixelRoomContentModerateRequest {
                            session: pixel_room_session(session),
                            mutation_id: arguments.mutation_id,
                            content_id: arguments.content_id,
                            expected_revision: arguments.expected_revision,
                            state: arguments.state,
                            reason: arguments.reason,
                            updated_at_unix_ms: now_unix_ms,
                        },
                        idempotency,
                        replay_expires_at_unix_ms,
                    )
                    .map_err(map_pixel_room_error)?;
                result
                    .content
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (json!({"result": result}), Some(origin))
            }
            (SERVER_PIXEL_ROOM_CONTENT_ID, _) => {
                return Err("remote.capability_operation_unsupported");
            }
            (SERVER_FORUM_CONTENT_ID, FORUM_BOARDS_LIST_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                serde_json::from_value::<EmptyArguments>(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                let boards = self
                    .forum
                    .list_boards(&forum_session(session))
                    .map_err(map_forum_error)?;
                for board in &boards {
                    board
                        .validate()
                        .map_err(|_| "remote.capability_response_invalid")?;
                }
                (json!({"boards": boards}), None)
            }
            (SERVER_FORUM_CONTENT_ID, FORUM_TAGS_LIST_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                serde_json::from_value::<EmptyArguments>(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                let tags = self
                    .forum
                    .list_tags(&forum_session(session))
                    .map_err(map_forum_error)?;
                for tag in &tags {
                    tag.validate()
                        .map_err(|_| "remote.capability_response_invalid")?;
                }
                (json!({"tags": tags}), None)
            }
            (SERVER_FORUM_CONTENT_ID, FORUM_THREADS_LIST_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                let arguments =
                    serde_json::from_value::<ForumThreadsListArguments>(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let (threads, has_more_threads) = self
                    .forum
                    .list_threads(
                        &forum_session(session),
                        &arguments.board_id,
                        arguments.before_updated_at_unix_ms,
                        arguments.before_thread_id.as_deref(),
                        arguments.limit,
                    )
                    .map_err(map_forum_error)?;
                for thread in &threads {
                    thread
                        .validate()
                        .map_err(|_| "remote.capability_response_invalid")?;
                }
                let next_cursor =
                    has_more_threads
                        .then(|| threads.last())
                        .flatten()
                        .map(|thread| {
                            json!({
                                "updated_at_unix_ms": thread.updated_at_unix_ms,
                                "thread_id": thread.thread_id,
                            })
                        });
                (
                    json!({
                        "threads": threads,
                        "has_more_threads": has_more_threads,
                        "next_cursor": next_cursor
                    }),
                    None,
                )
            }
            (SERVER_FORUM_CONTENT_ID, FORUM_THREAD_GET_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                let arguments =
                    serde_json::from_value::<ForumThreadGetArguments>(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let (thread, posts, store_has_more) = self
                    .forum
                    .get_thread(
                        &forum_session(session),
                        &arguments.thread_id,
                        arguments.after_created_at_unix_ms,
                        arguments.after_post_id.as_deref(),
                        arguments.post_limit,
                    )
                    .map_err(map_forum_error)?;
                thread
                    .validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                for post in &posts {
                    post.validate()
                        .map_err(|_| "remote.capability_response_invalid")?;
                }
                (
                    bounded_thread_get_data(request, thread, posts, store_has_more)?,
                    None,
                )
            }
            (SERVER_FORUM_CONTENT_ID, FORUM_LATEST_POSTS_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
                let arguments =
                    serde_json::from_value::<ForumLatestPostsArguments>(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let posts = self
                    .forum
                    .latest_posts(&forum_session(session), arguments.limit)
                    .map_err(map_forum_error)?;
                for post in &posts {
                    post.validate()
                        .map_err(|_| "remote.capability_response_invalid")?;
                }
                (json!({"posts": posts}), None)
            }
            (SERVER_FORUM_CONTENT_ID, FORUM_THREAD_CREATE_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                let arguments =
                    serde_json::from_value::<ForumThreadCreateArguments>(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let created = ServerForumThreadCreateRequest {
                    session: forum_session(session),
                    board_id: arguments.board_id,
                    title: arguments.title,
                    body_text: arguments.body_text,
                    tag_ids: arguments.tag_ids,
                    resource_quotes: Vec::new(),
                    created_at_unix_ms: now_unix_ms,
                };
                created
                    .validate()
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                let replay_expires_at_unix_ms = now_unix_ms
                    .checked_add(REPLAY_TTL_MS)
                    .ok_or("remote.idempotency_invalid")?;
                let ((thread, first_post), origin) = self
                    .forum
                    .create_thread_idempotent(&created, idempotency, replay_expires_at_unix_ms)
                    .map_err(map_forum_error)?;
                thread
                    .validate()
                    .and_then(|_| first_post.validate())
                    .map_err(|_| "remote.capability_response_invalid")?;
                (
                    json!({"thread": thread, "first_post": first_post}),
                    Some(origin),
                )
            }
            (SERVER_FORUM_CONTENT_ID, FORUM_REPLY_CREATE_ACTION) => {
                require_effect(request.effect, RemoteRequestEffect::Mutation)?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                let arguments =
                    serde_json::from_value::<ForumReplyCreateArguments>(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let created = ServerForumReplyCreateRequest {
                    session: forum_session(session),
                    thread_id: arguments.thread_id,
                    parent_post_id: arguments.parent_post_id,
                    quote_post_id: arguments.quote_post_id,
                    body_text: arguments.body_text,
                    resource_quotes: Vec::new(),
                    created_at_unix_ms: now_unix_ms,
                };
                created
                    .validate()
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                let replay_expires_at_unix_ms = now_unix_ms
                    .checked_add(REPLAY_TTL_MS)
                    .ok_or("remote.idempotency_invalid")?;
                let (post, origin) = self
                    .forum
                    .reply_idempotent(&created, idempotency, replay_expires_at_unix_ms)
                    .map_err(map_forum_error)?;
                post.validate()
                    .map_err(|_| "remote.capability_response_invalid")?;
                (json!({"post": post}), Some(origin))
            }
            (SERVER_FORUM_CONTENT_ID, _) => {
                return Err("remote.capability_operation_unsupported");
            }
            _ => return Err("remote.capability_adapter_unavailable"),
        };
        let result = WorkspaceRemoteCapabilityInvokeResult {
            content_id: request.content_id.clone(),
            action: request.action.clone(),
            data,
        };
        result
            .validate()
            .map_err(|_| "remote.capability_response_invalid")?;
        validate_explicit_server_result(session, request, &result)?;
        Ok((result, origin))
    }
}

pub fn remote_granted_capabilities(
    page: &WorkspacePageDeclaration,
    _role_kind: ServerRoleKind,
) -> Vec<String> {
    let mut capabilities = Vec::from([
        "workspace.membership.leave".to_owned(),
        "workspace.read".to_owned(),
    ]);
    if page_exposes_content(page, SERVER_FORUM_CONTENT_ID) {
        capabilities.push("forum.read".to_owned());
        capabilities.push("forum.write".to_owned());
    }
    if page_exposes_content(page, SERVER_CONVERSATION_CONTENT_ID) {
        capabilities.push("conversation.presence".to_owned());
        capabilities.push("conversation.read".to_owned());
        capabilities.push("conversation.write".to_owned());
    }
    if page_exposes_content(page, SERVER_PIXEL_ROOM_CONTENT_ID) {
        capabilities.push("pixel_room.asset.read".to_owned());
        capabilities.push("pixel_room.appearance.write".to_owned());
        capabilities.push("pixel_room.content.write".to_owned());
        capabilities.push("pixel_room.presence".to_owned());
        capabilities.push("pixel_room.read".to_owned());
    }
    capabilities.sort();
    capabilities
}

pub fn remote_pixel_room_resource_required_capability(
    operation: &str,
) -> Result<&'static str, &'static str> {
    if let Some(spec) = yichen_contracts::mobile_server_member_operation(operation)
        && spec.kind == yichen_contracts::MobileOperationKind::Resource
        && spec.content_id == SERVER_PIXEL_ROOM_CONTENT_ID
    {
        return Ok(spec.required_capability);
    }
    if crate::server_pixel_room_appearance::is_read(operation) {
        return Ok("pixel_room.read");
    }
    if crate::server_pixel_room_appearance::is_write(operation) {
        return Ok("pixel_room.appearance.write");
    }
    match operation {
        PIXEL_ROOM_ASSET_DESCRIBE_OPERATION | PIXEL_ROOM_ASSET_READ_RANGE_OPERATION => {
            Ok("pixel_room.asset.read")
        }
        PIXEL_ROOM_ASSET_UPLOAD_BEGIN_OPERATION
        | PIXEL_ROOM_ASSET_UPLOAD_CHUNK_OPERATION
        | PIXEL_ROOM_ASSET_UPLOAD_COMMIT_OPERATION
        | PIXEL_ROOM_ASSET_UPLOAD_ABORT_OPERATION
        | PIXEL_ROOM_ASSET_DELETE_OPERATION => Ok("pixel_room.asset.write"),
        _ => Err("remote.unsupported_operation"),
    }
}

pub fn remote_pixel_room_resource_effect(
    operation: &str,
) -> Result<RemoteRequestEffect, &'static str> {
    let capability = remote_pixel_room_resource_required_capability(operation)?;
    Ok(
        if matches!(
            capability,
            "pixel_room.asset.write" | "pixel_room.appearance.write"
        ) {
            RemoteRequestEffect::Mutation
        } else {
            RemoteRequestEffect::ReadOnly
        },
    )
}

fn negotiate_supported_capabilities(supported: Vec<String>, requested: &[String]) -> Vec<String> {
    let mut granted = requested
        .iter()
        .filter(|capability| {
            supported.binary_search(capability).is_ok()
                || (capability.as_str() == "workspace.page.read"
                    && supported
                        .binary_search_by(|value| value.as_str().cmp("workspace.read"))
                        .is_ok())
        })
        .cloned()
        .collect::<Vec<_>>();
    granted.sort();
    granted.dedup();
    granted
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArguments {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationDirectoryArguments {
    #[serde(default)]
    after_member_id: Option<String>,
    #[serde(default = "default_conversation_directory_limit")]
    limit: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationRosterArguments {
    #[serde(default)]
    after_actor_id: Option<String>,
    #[serde(default = "default_conversation_directory_limit")]
    limit: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationThreadsListArguments {
    #[serde(default)]
    snapshot_workspace_event_sequence: Option<u64>,
    #[serde(default)]
    before_workspace_event_sequence: Option<u64>,
    #[serde(default)]
    before_thread_id: Option<String>,
    #[serde(default = "default_conversation_thread_limit")]
    limit: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationMessagesListArguments {
    thread_id: String,
    #[serde(default)]
    before_thread_sequence: Option<u64>,
    #[serde(default = "default_conversation_message_limit")]
    limit: u32,
    #[serde(default)]
    run_cursor: Option<u64>,
    #[serde(default)]
    run_request_ids: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationMessageSendArguments {
    mutation_id: String,
    target: ServerConversationMessageTarget,
    #[serde(default)]
    reply_to_message_id: Option<String>,
    body_text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationReadUpdateArguments {
    mutation_id: String,
    thread_id: String,
    last_read_thread_sequence: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationPresenceUpdateArguments {
    mutation_id: String,
    #[serde(default)]
    presence: Option<ServerConversationPresenceDraft>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PixelRoomContentsListArguments {
    #[serde(default)]
    after_content_id: Option<String>,
    #[serde(default = "default_pixel_room_contents_limit")]
    limit: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PixelRoomDocumentUpdateArguments {
    mutation_id: String,
    expected_revision: u64,
    document: yichen_contracts::ServerPixelRoomDocument,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PixelRoomWorldReadArguments {
    channel: ServerPixelRoomWorldChannel,
    byte_offset: u32,
    max_bytes: u32,
    expected_revision: Option<u64>,
    expected_source_revision: Option<u64>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PixelRoomWorldPresenceUpdateArguments {
    mutation_id: String,
    actor_kind: ServerPixelRoomWorldActorKind,
    #[serde(default)]
    beichen_placement_intent: Option<yichen_contracts::ServerPixelRoomBeichenPlacementIntent>,
    view_id: String,
    presence: Option<ServerPixelRoomWorldPresenceDraft>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PixelRoomContentUpsertArguments {
    mutation_id: String,
    furniture_instance_id: String,
    #[serde(default)]
    expected_revision: Option<u64>,
    payload: ServerPixelRoomContentPayload,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PixelRoomContentDeleteArguments {
    mutation_id: String,
    content_id: String,
    expected_revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PixelRoomReadUpdateArguments {
    mutation_id: String,
    content_id: String,
    content_revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PixelRoomPresenceUpdateArguments {
    mutation_id: String,
    #[serde(default)]
    presence: Option<ServerPixelRoomPresenceDraft>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PixelRoomContentModerateArguments {
    mutation_id: String,
    content_id: String,
    expected_revision: u64,
    state: ServerPixelRoomContentState,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PixelRoomAssetDescribeArguments {
    asset_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PixelRoomAssetReadRangeArguments {
    asset_id: String,
    byte_offset: u64,
    max_bytes: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForumThreadCreateArguments {
    board_id: String,
    title: String,
    body_text: String,
    #[serde(default)]
    tag_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForumReplyCreateArguments {
    thread_id: String,
    #[serde(default)]
    parent_post_id: Option<String>,
    #[serde(default)]
    quote_post_id: Option<String>,
    body_text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForumLatestPostsArguments {
    #[serde(default = "default_latest_post_limit")]
    limit: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForumThreadsListArguments {
    board_id: String,
    #[serde(default)]
    before_updated_at_unix_ms: Option<u64>,
    #[serde(default)]
    before_thread_id: Option<String>,
    #[serde(default = "default_thread_limit")]
    limit: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForumThreadGetArguments {
    thread_id: String,
    #[serde(default)]
    after_created_at_unix_ms: Option<u64>,
    #[serde(default)]
    after_post_id: Option<String>,
    #[serde(default = "default_post_limit")]
    post_limit: u32,
}

const fn default_thread_limit() -> u32 {
    30
}

const fn default_conversation_directory_limit() -> u32 {
    100
}

const fn default_conversation_thread_limit() -> u32 {
    50
}

const fn default_conversation_message_limit() -> u32 {
    50
}

const fn default_post_limit() -> u32 {
    5
}

const fn default_latest_post_limit() -> u32 {
    8
}

const fn default_pixel_room_contents_limit() -> u32 {
    16
}

fn bounded_thread_get_data(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    thread: yichen_contracts::ServerForumThreadSummary,
    mut posts: Vec<yichen_contracts::ServerForumPost>,
    store_has_more: bool,
) -> Result<serde_json::Value, &'static str> {
    let mut trimmed_for_budget = false;
    loop {
        let has_more_posts = store_has_more || trimmed_for_budget;
        let next_cursor = has_more_posts.then(|| posts.last()).flatten().map(|post| {
            json!({
                "created_at_unix_ms": post.created_at_unix_ms,
                "post_id": post.post_id,
            })
        });
        let data = json!({
            "thread": thread.clone(),
            "posts": posts.clone(),
            "has_more_posts": has_more_posts,
            "next_cursor": next_cursor,
        });
        let candidate = WorkspaceRemoteCapabilityInvokeResult {
            content_id: request.content_id.clone(),
            action: request.action.clone(),
            data: data.clone(),
        };
        if candidate.validate().is_ok() {
            return Ok(data);
        }
        if posts.len() <= 1 {
            return Err("remote.capability_response_invalid");
        }
        posts.pop();
        trimmed_for_budget = true;
    }
}

enum FrameworkMessagePage {
    Legacy(ServerConversationMessagePage),
    ContentV1(ServerConversationContentMessagePageV1, yichen_server::ConversationMessageParts),
}

fn observed_framework_message_parts<'a>(
    messages: impl Iterator<Item = &'a ServerConversationMessage>,
    observed: &Value,
) -> Map<String, Value> {
    let Some(parts) = observed.get("message_parts").and_then(Value::as_object) else {
        return Map::new();
    };
    messages
        .filter(|message| message.author_role_id == "framework")
        .filter_map(|message| {
            let part = parts.get(&message.message_id)?.as_object()?;
            let ordinal = part.get("response_ordinal")?.as_u64()?;
            let count = part.get("response_segment_count")?.as_u64()?;
            if part.get("response_id")?.as_str()?.is_empty()
                || ordinal >= count
                || part.get("response_delivery_status").is_some_and(|status| {
                    !matches!(
                        status.as_str(),
                        Some("delivered" | "failed" | "publication_uncertain")
                    )
                })
                || part
                    .get("response_error_code")
                    .is_some_and(|code| !code.is_null() && !code.is_string())
            {
                return None;
            }
            let metadata = [
                "response_id",
                "response_ordinal",
                "response_segment_count",
                "response_delivery_status",
                "response_error_code",
            ]
            .into_iter()
            .filter_map(|key| part.get(key).map(|value| (key.to_owned(), value.clone())))
            .collect();
            Some((message.message_id.clone(), Value::Object(metadata)))
        })
        .collect()
}

fn bounded_framework_conversation_message_result(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    page: FrameworkMessagePage,
    mut observed: Value,
) -> Result<WorkspaceRemoteCapabilityInvokeResult, &'static str> {
    let content_v1 = matches!(&page, FrameworkMessagePage::ContentV1(..));
    let (page_key, page, mut parts) = match page {
        FrameworkMessagePage::Legacy(page) => {
            let parts = observed_framework_message_parts(page.messages.iter(), &observed);
            ("message_page", serde_json::to_value(page), parts)
        }
        FrameworkMessagePage::ContentV1(page, mut committed) => {
            let mut parts = observed_framework_message_parts(
                page.messages.iter().map(|row| &row.message),
                &observed,
            );
            // A sidecar can know only the first id of a multi-row publication.
            // The original transaction is authoritative, including for a device Bot.
            for row in &page.messages {
                let message = &row.message;
                if matches!(message.author_role_id.as_str(), "framework" | "guest_framework")
                    && let Some(part) = committed.remove(&message.message_id)
                    && part.is_valid()
                {
                    parts.insert(message.message_id.clone(), json!(part));
                }
            }
            ("content_message_page", serde_json::to_value(page), parts)
        }
    };
    let invalid = "remote.capability_response_invalid";
    let mut page = page.map_err(|_| invalid)?;
    let mut data = Map::new();
    if let Some(fields) = observed.as_object_mut() {
        for key in [
            "framework_runs",
            "runs_next_cursor",
            "run_request_ids",
            "framework_state_error",
        ] {
            if let Some(value) = fields.remove(key) {
                data.insert(key.to_owned(), value);
            }
        }
    }
    // Legacy clients still read inline metadata; the strict V1 page is not extended.
    if content_v1 {
        if !parts.is_empty() {
            data.insert("message_parts".into(), Value::Object(parts));
        }
    } else if !parts.is_empty() {
        for message in page["messages"].as_array_mut().ok_or(invalid)? {
            let fields = message.as_object_mut().ok_or(invalid)?;
            if let Some(Value::Object(metadata)) = fields
                .get("message_id")
                .and_then(Value::as_str)
                .and_then(|id| parts.remove(id))
            {
                fields.extend(metadata);
            }
        }
    }
    data.insert(page_key.into(), page);
    let mut result = WorkspaceRemoteCapabilityInvokeResult {
        content_id: request.content_id.clone(),
        action: request.action.clone(),
        data: Value::Object(data),
    };
    while result.validate().is_err() {
        let page = &mut result.data[page_key];
        let messages = page["messages"].as_array_mut().ok_or(invalid)?;
        if messages.len() <= 1 {
            return Err(invalid);
        }
        let removed = messages.remove(0);
        let first = if content_v1 {
            &messages[0]["message"]
        } else {
            &messages[0]
        };
        let next = first["thread_sequence"].as_u64().ok_or(invalid)?;
        page["next_before_thread_sequence"] = json!(next);
        let fields = result.data.as_object_mut().ok_or(invalid)?;
        if let Some(parts) = fields.get_mut("message_parts").and_then(Value::as_object_mut) {
            let id = removed["message"]["message_id"].as_str().ok_or(invalid)?;
            parts.remove(id);
            if parts.is_empty() {
                fields.remove("message_parts");
            }
        }
    }
    Ok(result)
}

fn bounded_conversation_roster_data(
    request:&WorkspaceRemoteCapabilityInvokeRequest,
    mut page:yichen_contracts::ServerConversationRosterPage,
) -> Result<serde_json::Value,&'static str> {
    let store_has_more=page.next_after_actor_id.is_some();
    let mut trimmed=false;
    loop {
        page.next_after_actor_id=(store_has_more||trimmed).then(||page.entries.last().map(|entry|entry.actor_id.clone())).flatten();
        let data=json!({"roster":page.clone()});
        let candidate=WorkspaceRemoteCapabilityInvokeResult {content_id:request.content_id.clone(),action:request.action.clone(),data:data.clone()};
        if page.validate().is_ok() && candidate.validate().is_ok() {return Ok(data);}
        if page.entries.len()<=1 {return Err("remote.capability_response_invalid");}
        page.entries.pop();
        trimmed=true;
    }
}

fn roster_owner_history_allowed(origin:ConversationExecutionOrigin,native_owner:bool) -> bool {
    origin==ConversationExecutionOrigin::LocalHost && native_owner
}

fn directory_current_business_account(
    projection: Option<&CurrentBusinessAccountProjection>,
    session: &RemoteCapabilitySession<'_>,
) -> Result<Option<String>, &'static str> {
    projection.map(|project| project(session.workspace_id(), session.member_id()))
        .transpose().map(Option::flatten)
}

fn bounded_conversation_directory_data(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    mut page: yichen_contracts::ServerConversationDirectoryPage,
    current_business_account_id: Option<&str>,
) -> Result<serde_json::Value, &'static str> {
    let store_has_more = page.next_after_member_id.is_some();
    let mut trimmed_for_budget = false;
    loop {
        page.next_after_member_id = (store_has_more || trimmed_for_budget)
            .then(|| page.members.last().map(|member| member.member_id.clone()))
            .flatten();
        let mut data = json!({"directory": page.clone()});
        if let Some(account_id) = current_business_account_id {
            data["current_business_account_id"] = json!(account_id);
        }
        let candidate = WorkspaceRemoteCapabilityInvokeResult {
            content_id: request.content_id.clone(),
            action: request.action.clone(),
            data: data.clone(),
        };
        if page.validate().is_ok() && candidate.validate().is_ok() {
            return Ok(data);
        }
        if page.members.len() <= 1 {
            return Err("remote.capability_response_invalid");
        }
        page.members.pop();
        trimmed_for_budget = true;
    }
}

fn bounded_conversation_thread_data(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    mut page: yichen_contracts::ServerConversationThreadPage,
) -> Result<serde_json::Value, &'static str> {
    let store_has_more = page.next_before_thread_id.is_some();
    let mut trimmed_for_budget = false;
    loop {
        let next = (store_has_more || trimmed_for_budget)
            .then(|| {
                page.threads.last().map(|thread| {
                    (
                        thread.latest_workspace_event_sequence,
                        thread.thread_id.clone(),
                    )
                })
            })
            .flatten();
        page.next_before_workspace_event_sequence = next.as_ref().map(|value| value.0);
        page.next_before_thread_id = next.map(|value| value.1);
        let data = json!({"thread_page": page.clone()});
        let candidate = WorkspaceRemoteCapabilityInvokeResult {
            content_id: request.content_id.clone(),
            action: request.action.clone(),
            data: data.clone(),
        };
        if page.validate().is_ok() && candidate.validate().is_ok() {
            return Ok(data);
        }
        if page.threads.len() <= 1 {
            return Err("remote.capability_response_invalid");
        }
        page.threads.pop();
        trimmed_for_budget = true;
    }
}

#[must_use]
pub fn remote_content_has_adapter(content_id: &str) -> bool {
    remote_adapter_content_kind(content_id).is_some()
}

#[must_use]
pub fn remote_adapter_content_kind(content_id: &str) -> Option<ServerContentKind> {
    match content_id {
        SERVER_CONVERSATION_CONTENT_ID => Some(ServerContentKind::Module),
        SERVER_FORUM_CONTENT_ID => Some(ServerContentKind::Module),
        SERVER_PIXEL_ROOM_CONTENT_ID => Some(ServerContentKind::Module),
        _ if crate::remote_component_instances::embedded_component_supported(content_id) => {
            Some(ServerContentKind::Component)
        }
        _ => None,
    }
}

pub fn remote_required_capability(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<&'static str, &'static str> {
    if let Some(spec)=yichen_contracts::mobile_conversation_content_operation(&request.action)
        .or_else(||yichen_contracts::mobile_conversation_file_operation(&request.action))
        .or_else(||mobile_server_guest_operation(&request.action))
        &&spec.content_id==request.content_id {
        require_effect(request.effect,spec.effect)?;return Ok(spec.required_capability);
    }
    if let Some(spec) = yichen_contracts::mobile_server_member_operation(&request.action)
        && spec.kind == yichen_contracts::MobileOperationKind::Capability
        && spec.content_id == request.content_id
    {
        require_effect(request.effect, spec.effect)?;
        return Ok(spec.required_capability);
    }
    if crate::personal_pixel_room::is_projection_action(&request.content_id, &request.action) {
        return crate::personal_pixel_room::required_projection_capability(request);
    }
    if crate::personal_pixel_room::is_room_action(&request.content_id, &request.action) {
        return Ok("workspace.read");
    }
    if crate::remote_component_instances::is_component_action(&request.action) {
        return Ok("workspace.read");
    }
    match (request.content_id.as_str(), request.action.as_str()) {
        (
            "framework.beichen",
            "framework.profile"
            | "framework.session_list"
            | "framework.session_create"
            | "framework.session_rename"
            | "framework.session_close"
            | "framework.messages"
            | "framework.content_messages_v1"
            | "framework.live_poll"
            | "framework.send"
            | "framework.respond"
            | "framework.cancel",
        ) => Ok("workspace.read"),
        (
            SERVER_CONVERSATION_CONTENT_ID,
            CONVERSATION_GROUP_CREATE_ACTION
            | CONVERSATION_GROUP_DISSOLVE_ACTION
            | CONVERSATION_GUEST_AI_PUBLISH_ACTION,
        ) => Ok("conversation.write"),
        (SERVER_CONVERSATION_CONTENT_ID, CONVERSATION_GUEST_AI_STATUS_ACTION) => {
            Ok("pixel_room.presence")
        }
        (SERVER_CONVERSATION_CONTENT_ID, _) => Err("remote.capability_operation_unsupported"),
        (
            SERVER_FORUM_CONTENT_ID,
            FORUM_BOARDS_LIST_ACTION
            | FORUM_TAGS_LIST_ACTION
            | FORUM_THREADS_LIST_ACTION
            | FORUM_THREAD_GET_ACTION
            | FORUM_LATEST_POSTS_ACTION,
        ) => Ok("forum.read"),
        (SERVER_FORUM_CONTENT_ID, FORUM_THREAD_CREATE_ACTION | FORUM_REPLY_CREATE_ACTION) => {
            Ok("forum.write")
        }
        (SERVER_FORUM_CONTENT_ID, _) => Err("remote.capability_operation_unsupported"),
        (
            SERVER_PIXEL_ROOM_CONTENT_ID,
            PIXEL_ROOM_SNAPSHOT_ACTION
            | PIXEL_ROOM_WORLD_READ_ACTION
            | PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION
            | PIXEL_ROOM_DOCUMENT_GET_ACTION
            | PIXEL_ROOM_CONTENTS_LIST_ACTION
            | PIXEL_ROOM_PRESENCE_LIST_ACTION
            | PIXEL_ROOM_READ_UPDATE_ACTION
            | PIXEL_ROOM_MAP_WRITE_PART_ACTION
            | PIXEL_ROOM_MAP_UPLOAD_ABORT_ACTION,
        ) => Ok("pixel_room.read"),
        (
            SERVER_PIXEL_ROOM_CONTENT_ID,
            PIXEL_ROOM_PRESENCE_UPDATE_ACTION | PIXEL_ROOM_WORLD_PRESENCE_UPDATE_ACTION,
        ) => Ok("pixel_room.presence"),
        (
            SERVER_PIXEL_ROOM_CONTENT_ID,
            PIXEL_ROOM_CONTENT_UPSERT_ACTION
            | PIXEL_ROOM_CONTENT_DELETE_ACTION
            | PIXEL_ROOM_WORLD_WRITE_PART_ACTION,
        ) => Ok("pixel_room.content.write"),
        (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_WORLD_UPLOAD_ABORT_ACTION) => {
            Ok("pixel_room.content.write")
        }
        (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_DOCUMENT_UPDATE_ACTION) => {
            Ok("pixel_room.structure.write")
        }
        (SERVER_PIXEL_ROOM_CONTENT_ID, PIXEL_ROOM_CONTENT_MODERATE_ACTION) => {
            Ok("pixel_room.moderate")
        }
        (SERVER_PIXEL_ROOM_CONTENT_ID, _) => Err("remote.capability_operation_unsupported"),
        _ => Err("remote.capability_adapter_unavailable"),
    }
}

pub(crate) fn validate_personal_projection_send_arguments(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<(), &'static str> {
    let arguments: ConversationMessageSendArguments =
        serde_json::from_value(request.arguments.clone())
            .map_err(|_| "remote.capability_arguments_invalid")?;
    if request.idempotency_key.as_deref() != Some(arguments.mutation_id.as_str()) {
        return Err("remote.idempotency_binding_invalid");
    }
    Ok(())
}

fn authorize_guest_ai_origin(
    action: &str,
    origin: ConversationExecutionOrigin,
) -> Result<(), &'static str> {
    if origin == ConversationExecutionOrigin::LocalHost
        && (mobile_server_guest_operation(action).is_some()
            || matches!(
                action,
                CONVERSATION_GUEST_AI_PUBLISH_ACTION | CONVERSATION_GUEST_AI_STATUS_ACTION
            ))
    {
        return Err("remote.capability_forbidden");
    }
    Ok(())
}

fn managed_server_session_result(
    session: &RemoteCapabilitySession<'_>,
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    result: &impl serde::Serialize,
) -> Result<serde_json::Value, &'static str> {
    let invalid = if request.effect == RemoteRequestEffect::Mutation { "remote.mutation_outcome_unknown" }
        else { "remote.capability_response_invalid" };
    let result = serde_json::to_value(result).map_err(|_| invalid)?;
    crate::remote_capability_commands::validate_managed_session_result(
        yichen_contracts::ConversationSessionAuthorityV1::Server,
        session.workspace_id(), &request.action, &request.arguments, &result,
    ).map_err(|_| invalid)?;
    Ok(json!({"result": result}))
}

fn validate_explicit_server_result(
    session: &RemoteCapabilitySession<'_>,
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    result: &WorkspaceRemoteCapabilityInvokeResult,
) -> Result<(), &'static str> {
    crate::remote_capability_commands::validate_explicit_direct_thread_result(request, result, session.member_id())
        .map_err(|_| "remote.mutation_outcome_unknown")
}

fn conversation_session(session: &RemoteCapabilitySession<'_>) -> ServerConversationSessionRequest {
    ServerConversationSessionRequest {
        workspace_id: session.workspace_id().to_owned(),
        session_id: session.session_id().to_owned(),
        member_id: session.member_id().to_owned(),
        session_policy_generation: session.policy_generation(),
    }
}

fn forum_session(session: &RemoteCapabilitySession<'_>) -> ServerForumSessionRequest {
    ServerForumSessionRequest {
        workspace_id: session.workspace_id().to_owned(),
        session_id: session.session_id().to_owned(),
        member_id: session.member_id().to_owned(),
        session_policy_generation: session.policy_generation(),
    }
}

fn pixel_room_session(session: &RemoteCapabilitySession<'_>) -> ServerPixelRoomSessionRequest {
    ServerPixelRoomSessionRequest {
        workspace_id: session.workspace_id().to_owned(),
        session_id: session.session_id().to_owned(),
        member_id: session.member_id().to_owned(),
        session_policy_generation: session.policy_generation(),
    }
}

fn authorize_content(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    session: &RemoteCapabilitySession<'_>,
    page: &WorkspacePageDeclaration,
) -> Result<(), &'static str> {
    if !remote_content_has_adapter(&request.content_id) {
        return Err("remote.capability_adapter_unavailable");
    }
    if page.kind != WorkspaceEntryKind::Server
        || request.workspace_id != session.workspace_id()
        || request.workspace_id != page.workspace_id
    {
        return Err("remote.capability_workspace_mismatch");
    }
    if !page_exposes_content(page, &request.content_id) {
        return Err("remote.capability_forbidden");
    }
    Ok(())
}

fn reject_retired_pixel_room_write(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<(), &'static str> {
    if request.content_id == SERVER_PIXEL_ROOM_CONTENT_ID
        && matches!(
            request.action.as_str(),
            PIXEL_ROOM_DOCUMENT_UPDATE_ACTION
                | PIXEL_ROOM_CONTENT_UPSERT_ACTION
                | PIXEL_ROOM_CONTENT_DELETE_ACTION
                | PIXEL_ROOM_CONTENT_MODERATE_ACTION
                | PIXEL_ROOM_PRESENCE_UPDATE_ACTION
                | PIXEL_ROOM_WORLD_WRITE_PART_ACTION
                | PIXEL_ROOM_WORLD_UPLOAD_ABORT_ACTION
        )
    {
        return Err("remote.pixel_room_world_read_only");
    }
    Ok(())
}

fn reject_pixel_room_resource_from_capability(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<(), &'static str> {
    if request.content_id == SERVER_PIXEL_ROOM_CONTENT_ID
        && request.action.starts_with("pixel_room.asset.")
    {
        Err("remote.resource_operation_required")
    } else {
        Ok(())
    }
}

fn page_exposes_content(page: &WorkspacePageDeclaration, content_id: &str) -> bool {
    match remote_adapter_content_kind(content_id) {
        Some(ServerContentKind::Module) => page.fixed_modules.iter().any(|module| {
            module.module_id == content_id
                && match content_id {
                    SERVER_CONVERSATION_CONTENT_ID => {
                        module.kind == WorkspaceFixedModuleKind::Conversation
                    }
                    SERVER_FORUM_CONTENT_ID => module.kind == WorkspaceFixedModuleKind::Forum,
                    SERVER_PIXEL_ROOM_CONTENT_ID => {
                        module.kind == WorkspaceFixedModuleKind::PixelRoom
                    }
                    _ => false,
                }
                && module.availability == WorkspacePageAvailability::Available
                && module.service_mode == Some(WorkspaceModuleServiceMode::WorkspaceService)
        }),
        Some(ServerContentKind::Component) => page.components.iter().any(|component| {
            component.component_id == content_id
                && component.availability == WorkspacePageAvailability::Available
                && component.service_mode == Some(ComponentServiceMode::WorkspaceService)
        }),
        Some(ServerContentKind::Channel) => page.channels.iter().any(|channel| {
            channel.channel_id == content_id
                && channel.availability == WorkspacePageAvailability::Available
                && channel.service_mode == Some(WorkspaceModuleServiceMode::WorkspaceService)
        }),
        None => false,
    }
}

fn require_effect(
    actual: RemoteRequestEffect,
    expected: RemoteRequestEffect,
) -> Result<(), &'static str> {
    if actual == expected {
        Ok(())
    } else {
        Err("remote.capability_effect_mismatch")
    }
}

fn require_mutation_binding(
    mutation_id: &str,
    idempotency: &IdempotencyContext,
) -> Result<(), &'static str> {
    if mutation_id == idempotency.key {
        Ok(())
    } else {
        Err("remote.idempotency_binding_invalid")
    }
}

fn map_conversation_error(error: ServerConversationError) -> &'static str {
    match error.kind() {
        ServerConversationErrorKind::InvalidInput => "remote.capability_arguments_invalid",
        ServerConversationErrorKind::OutcomeUnknown => "remote.mutation_outcome_unknown",
        ServerConversationErrorKind::LegacySettlementRequired => "workspace.legacy_settlement_required",
        ServerConversationErrorKind::IdempotencyConflict => "remote.idempotency_conflict",
        ServerConversationErrorKind::IdempotencyCapacityReached => {
            "remote.idempotency_capacity_reached"
        }
        ServerConversationErrorKind::NotFound => "remote.capability_target_not_found",
        ServerConversationErrorKind::SessionClosed => "conversation.session_closed",
        ServerConversationErrorKind::SessionRevisionConflict => "conversation.session_revision_conflict",
        ServerConversationErrorKind::AccessDenied => "remote.capability_forbidden",
        ServerConversationErrorKind::TargetOffline => "conversation.target_offline",
        ServerConversationErrorKind::FilesTargetUnsupported => "conversation.files_target_unsupported",
        ServerConversationErrorKind::StalePolicy => "server.policy_generation_changed",
        ServerConversationErrorKind::StaleSnapshot => "remote.capability_refresh_required",
        ServerConversationErrorKind::Unavailable | ServerConversationErrorKind::DatabaseFailure => {
            "remote.capability_temporarily_unavailable"
        }
        ServerConversationErrorKind::CorruptRecord | ServerConversationErrorKind::CryptoFailed => {
            "remote.capability_internal_failure"
        }
    }
}

fn map_forum_error(error: ServerForumError) -> &'static str {
    match error.kind() {
        ServerForumErrorKind::InvalidInput => "remote.capability_arguments_invalid",
        ServerForumErrorKind::IdempotencyConflict => "remote.idempotency_conflict",
        ServerForumErrorKind::IdempotencyCapacityReached => "remote.idempotency_capacity_reached",
        ServerForumErrorKind::NotFound => "remote.capability_target_not_found",
        ServerForumErrorKind::AccessDenied => "remote.capability_forbidden",
        ServerForumErrorKind::StalePolicy => "server.policy_generation_changed",
        ServerForumErrorKind::ForumDisabled => "remote.capability_disabled",
        ServerForumErrorKind::Unavailable | ServerForumErrorKind::DatabaseFailure => {
            "remote.capability_temporarily_unavailable"
        }
        ServerForumErrorKind::CorruptRecord | ServerForumErrorKind::CryptoFailed => {
            "remote.capability_internal_failure"
        }
    }
}

pub(crate) fn map_pixel_room_error(error: ServerPixelRoomError) -> &'static str {
    match error.kind() {
        ServerPixelRoomErrorKind::InvalidInput => "remote.capability_arguments_invalid",
        ServerPixelRoomErrorKind::IdempotencyConflict => "remote.idempotency_conflict",
        ServerPixelRoomErrorKind::IdempotencyCapacityReached => {
            "remote.idempotency_capacity_reached"
        }
        ServerPixelRoomErrorKind::NotFound => "pixel_room.target_not_found",
        ServerPixelRoomErrorKind::AccessDenied | ServerPixelRoomErrorKind::ContentForbidden => {
            "pixel_room.content_forbidden"
        }
        ServerPixelRoomErrorKind::StructureForbidden => "pixel_room.structure_forbidden",
        ServerPixelRoomErrorKind::StalePolicy => "server.policy_generation_changed",
        ServerPixelRoomErrorKind::RevisionConflict => "pixel_room.revision_conflict",
        ServerPixelRoomErrorKind::ContentKindNotAllowed => "pixel_room.content_kind_not_allowed",
        ServerPixelRoomErrorKind::FurnitureOccupied => "pixel_room.furniture_occupied",
        ServerPixelRoomErrorKind::AssetNotFound => "pixel_room.asset_not_found",
        ServerPixelRoomErrorKind::AssetForbidden => "pixel_room.asset_forbidden",
        ServerPixelRoomErrorKind::AssetIntegrityMismatch => "pixel_room.asset_integrity_mismatch",
        ServerPixelRoomErrorKind::AssetQuotaExceeded => "pixel_room.asset_quota_exceeded",
        ServerPixelRoomErrorKind::AssetInUse => "pixel_room.asset_in_use",
        ServerPixelRoomErrorKind::UploadExpired => "pixel_room.upload_expired",
        ServerPixelRoomErrorKind::UploadOffsetConflict => "pixel_room.upload_offset_conflict",
        ServerPixelRoomErrorKind::Unavailable | ServerPixelRoomErrorKind::DatabaseFailure => {
            "pixel_room.temporarily_unavailable"
        }
        ServerPixelRoomErrorKind::FutureVersion => "pixel_room.future_version",
        ServerPixelRoomErrorKind::CorruptRecord | ServerPixelRoomErrorKind::CryptoFailed => {
            "remote.capability_internal_failure"
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use super::*;
    use yichen_contracts::{
        CONVERSATION_CONTENT_MESSAGES_ACTION, ConversationContentV1,
        ServerConversationContentMessageV1, ServerForumContentState, ServerForumPost,
        ServerForumResourceQuote, ServerForumResourceScope, ServerForumThreadSummary,
        ServerRoleKind, ServerSessionState, WORKSPACE_REMOTE_CAPABILITY_MAX_RESULT_BYTES,
        WORKSPACE_PAGE_SCHEMA_VERSION, WorkspaceChannelDeclaration, WorkspaceComponentSlot,
        WorkspaceFixedModuleDeclaration, WorkspaceFixedModuleKind,
    };

    pub(super) fn page(availability: WorkspacePageAvailability) -> WorkspacePageDeclaration {
        WorkspacePageDeclaration {
            public_description: None,
            schema_version: WORKSPACE_PAGE_SCHEMA_VERSION,
            workspace_id: "1".repeat(32),
            display_name: "Server".to_owned(),
            kind: WorkspaceEntryKind::Server,
            fixed_modules: vec![WorkspaceFixedModuleDeclaration {
                module_id: SERVER_FORUM_CONTENT_ID.to_owned(),
                display_name: "Forum".to_owned(),
                kind: WorkspaceFixedModuleKind::Forum,
                availability,
                service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
            }],
            components: Vec::new(),
            channels: Vec::new(),
            missing_components: Vec::new(),
        }
    }

    fn established_session() -> ServerSessionEstablished {
        ServerSessionEstablished {
            session_id: "2".repeat(32),
            server_id: "4".repeat(32),
            workspace_id: "1".repeat(32),
            member_id: "3".repeat(32),
            person_id: "5".repeat(64),
            device_id: "6".repeat(32),
            state: ServerSessionState::Active,
            policy_generation: 1,
            created_at_unix_ms: 1,
            idle_expires_at_unix_ms: 2,
            expires_at_unix_ms: 3,
        }
    }

    fn session() -> RemoteCapabilitySession<'static> {
        static ESTABLISHED_SESSION: OnceLock<ServerSessionEstablished> = OnceLock::new();
        let established = ESTABLISHED_SESSION.get_or_init(established_session);
        RemoteCapabilitySession::from_established(
            established,
            &established.workspace_id,
            &established.session_id,
        )
        .expect("authenticated session context")
    }

    #[test]
    fn authenticated_session_context_preserves_the_server_actor_and_rejects_missing_identity() {
        let established = established_session();
        let context = RemoteCapabilitySession::from_established(
            &established,
            &established.workspace_id,
            &established.session_id,
        )
        .expect("valid server session");
        assert_eq!(context.workspace_id(), established.workspace_id);
        assert_eq!(context.member_id(), established.member_id);
        assert_eq!(context.actor_person_id(), established.person_id);
        assert_eq!(context.actor_device_id(), established.device_id);

        let mut missing_person = established.clone();
        missing_person.person_id.clear();
        assert_eq!(
            RemoteCapabilitySession::from_established(
                &missing_person,
                &missing_person.workspace_id,
                &missing_person.session_id,
            )
            .err(),
            Some("remote.authenticated_session_invalid")
        );
        let mut missing_device = established;
        missing_device.device_id.clear();
        assert_eq!(
            RemoteCapabilitySession::from_established(
                &missing_device,
                &missing_device.workspace_id,
                &missing_device.session_id,
            )
            .err(),
            Some("remote.authenticated_session_invalid")
        );
        assert_eq!(
            RemoteCapabilitySession::from_established(
                &established_session(),
                &"7".repeat(32),
                &"2".repeat(32),
            )
            .err(),
            Some("remote.authenticated_session_binding_invalid")
        );
    }

    fn request() -> WorkspaceRemoteCapabilityInvokeRequest {
        WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: "1".repeat(32),
            content_id: SERVER_FORUM_CONTENT_ID.to_owned(),
            action: FORUM_BOARDS_LIST_ACTION.to_owned(),
            effect: RemoteRequestEffect::ReadOnly,
            idempotency_key: None,
            arguments: json!({}),
        }
    }

    fn conversation_request(
        action: &str,
        effect: RemoteRequestEffect,
    ) -> WorkspaceRemoteCapabilityInvokeRequest {
        WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: "1".repeat(32),
            content_id: SERVER_CONVERSATION_CONTENT_ID.to_owned(),
            action: action.to_owned(),
            effect,
            idempotency_key: (effect == RemoteRequestEffect::Mutation).then(|| "ab".repeat(16)),
            arguments: json!({}),
        }
    }

    fn conversation_page() -> WorkspacePageDeclaration {
        WorkspacePageDeclaration {
            public_description: None,
            schema_version: WORKSPACE_PAGE_SCHEMA_VERSION,
            workspace_id: "1".repeat(32),
            display_name: "Server".to_owned(),
            kind: WorkspaceEntryKind::Server,
            fixed_modules: vec![WorkspaceFixedModuleDeclaration {
                module_id: SERVER_CONVERSATION_CONTENT_ID.to_owned(),
                display_name: "Conversation".to_owned(),
                kind: WorkspaceFixedModuleKind::Conversation,
                availability: WorkspacePageAvailability::Available,
                service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
            }],
            components: Vec::new(),
            channels: Vec::new(),
            missing_components: Vec::new(),
        }
    }

    #[test]
    fn mobile_content_profile_directory_current_business_id_is_outer_optional_and_keeps_internal_pagination() {
        let creator = crate::server_runtime_binding::VerifiedLocalServerCreator::synthetic_for_authority_test();
        let owner = creator.member_ref().to_owned();
        let directory = yichen_contracts::ServerConversationDirectoryPage {
            members: vec![yichen_contracts::ServerConversationMember {member_id: owner.clone(), display_name: "Owner".into(),
                role_id: "core_administrator".into(), role_label: "Owner".into(), is_self: true, presence: None}],
            next_after_member_id: Some(owner.clone()),
            public_history_visibility: yichen_contracts::ServerConversationPublicHistoryVisibility::AllActiveMembers,
        };
        let request = conversation_request(CONVERSATION_DIRECTORY_ACTION, RemoteRequestEffect::ReadOnly);
        let account_id = creator.project_member(&owner);
        assert_eq!(account_id, creator.business_account_id());
        assert_eq!(account_id.len(), 64);
        let data = bounded_conversation_directory_data(&request, directory.clone(), Some(&account_id)).unwrap();
        assert_eq!(data["current_business_account_id"], account_id);
        assert_eq!(data["directory"], serde_json::to_value(&directory).unwrap());
        assert_eq!(data["directory"]["members"][0]["member_id"], owner);
        assert_eq!(data["directory"]["next_after_member_id"], creator.member_ref());
        let other = "8".repeat(32);
        let data = bounded_conversation_directory_data(&request, directory.clone(), Some(&creator.project_member(&other))).unwrap();
        assert_eq!(data["current_business_account_id"], other);
        let unknown = bounded_conversation_directory_data(&request, directory, None).unwrap();
        assert!(unknown.get("current_business_account_id").is_none());
    }

    #[test]
    fn mobile_content_profile_directory_projection_runs_once_for_authenticated_caller_not_per_member() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let projection: CurrentBusinessAccountProjection = Arc::new(move |workspace, member| {
            assert_eq!(workspace, "1".repeat(32));
            assert_eq!(member, "3".repeat(32));
            seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(Some(member.to_owned()))
        });
        assert_eq!(directory_current_business_account(Some(&projection), &session()).unwrap(), Some("3".repeat(32)));
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(directory_current_business_account(None, &session()).unwrap(), None);
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[test]
    fn current_page_is_the_authoritative_content_gate() {
        authorize_content(
            &request(),
            &session(),
            &page(WorkspacePageAvailability::Available),
        )
        .expect("available to this role");
        assert_eq!(
            authorize_content(
                &request(),
                &session(),
                &page(WorkspacePageAvailability::Blocked)
            ),
            Err("remote.capability_forbidden")
        );
    }

    #[test]
    fn content_gate_rejects_workspace_and_service_mode_substitution() {
        let mut mismatched = request();
        mismatched.workspace_id = "4".repeat(32);
        assert_eq!(
            authorize_content(
                &mismatched,
                &session(),
                &page(WorkspacePageAvailability::Available)
            ),
            Err("remote.capability_workspace_mismatch")
        );
        let mut local_only = page(WorkspacePageAvailability::Available);
        local_only.fixed_modules[0].service_mode = Some(WorkspaceModuleServiceMode::LocalOnly);
        assert_eq!(
            authorize_content(&request(), &session(), &local_only),
            Err("remote.capability_forbidden")
        );
    }

    #[test]
    fn legacy_workspace_page_read_capability_is_preserved_as_a_read_alias() {
        let granted = negotiate_supported_capabilities(
            vec!["workspace.read".to_owned()],
            &["workspace.page.read".to_owned()],
        );
        assert_eq!(granted, vec!["workspace.page.read"]);
    }

    #[test]
    fn latest_posts_and_reply_use_distinct_read_write_capabilities() {
        let mut latest = request();
        latest.action = FORUM_LATEST_POSTS_ACTION.to_owned();
        assert_eq!(remote_required_capability(&latest), Ok("forum.read"));

        let mut tags = request();
        tags.action = FORUM_TAGS_LIST_ACTION.to_owned();
        assert_eq!(remote_required_capability(&tags), Ok("forum.read"));

        let mut reply = request();
        reply.action = FORUM_REPLY_CREATE_ACTION.to_owned();
        reply.effect = RemoteRequestEffect::Mutation;
        reply.idempotency_key = Some("ab".repeat(16));
        assert_eq!(remote_required_capability(&reply), Ok("forum.write"));
        assert_eq!(
            require_effect(reply.effect, RemoteRequestEffect::ReadOnly),
            Err("remote.capability_effect_mismatch")
        );
    }

    #[test]
    fn conversation_actions_have_distinct_least_privilege_capabilities() {
        assert_eq!(
            remote_required_capability(&conversation_request(
                CONVERSATION_DIRECTORY_ACTION,
                RemoteRequestEffect::ReadOnly,
            )),
            Ok("conversation.read")
        );
        assert_eq!(
            remote_required_capability(&conversation_request(
                CONVERSATION_MESSAGE_SEND_ACTION,
                RemoteRequestEffect::Mutation,
            )),
            Ok("conversation.write")
        );
        assert_eq!(
            remote_required_capability(&conversation_request(
                CONVERSATION_PRESENCE_UPDATE_ACTION,
                RemoteRequestEffect::Mutation,
            )),
            Ok("conversation.presence")
        );
    }

    #[test]
    fn round2_mobile_manifest_matches_every_host_action_effect_and_resource_without_grants() {
        use yichen_contracts::{MobileOperationKind as Kind, MobileServerMemberOperation as Operation};
        let mobile = ServerContentProfile::Mobile;
        for &operation in Operation::ALL {
            let spec = operation.spec();
            let opposite = match spec.effect {
                RemoteRequestEffect::ReadOnly => RemoteRequestEffect::Mutation,
                RemoteRequestEffect::Mutation => RemoteRequestEffect::ReadOnly,
            };
            match spec.kind {
                Kind::Capability => {
                    let mut invocation = conversation_request(spec.action, spec.effect);
                    invocation.content_id = spec.content_id.to_owned();
                    assert_eq!(remote_required_capability(&invocation), Ok(spec.required_capability), "{}", spec.action);
                    assert!(mobile.permits_capability(spec.content_id, spec.action));
                    invocation.effect = opposite;
                    assert_eq!(remote_required_capability(&invocation), Err("remote.capability_effect_mismatch"), "{}", spec.action);
                    assert!(!mobile.permits_capability("server.forum", spec.action));
                }
                Kind::Resource => {
                    assert_eq!(remote_pixel_room_resource_required_capability(spec.action), Ok(spec.required_capability), "{}", spec.action);
                    assert_eq!(remote_pixel_room_resource_effect(spec.action), Ok(spec.effect), "{}", spec.action);
                    assert!(mobile.permits_resource(spec.content_id, spec.action, spec.effect));
                    assert!(!mobile.permits_resource(spec.content_id, spec.action, opposite));
                    assert!(!mobile.permits_resource("server.conversation", spec.action, spec.effect));
                }
                Kind::Session => {
                    assert_eq!(spec.action, yichen_interconnect::client::KEEPALIVE_OPERATION);
                    assert_eq!(spec.required_capability, "workspace.read");
                    assert!(!mobile.permits_capability(spec.content_id, spec.action));
                }
            }
        }
        for action in [CONVERSATION_GROUP_CREATE_ACTION, CONVERSATION_GROUP_DISSOLVE_ACTION,
            CONVERSATION_GROUP_MANAGE_LIST_ACTION, CONVERSATION_GROUP_MANAGE_DISSOLVE_ACTION,
            CONVERSATION_GUEST_AI_PUBLISH_ACTION, CONVERSATION_GUEST_AI_STATUS_ACTION, "workspace.raw"] {
            assert!(!mobile.permits_capability(SERVER_CONVERSATION_CONTENT_ID, action));
        }
        assert!(!mobile.permits_resource(SERVER_PIXEL_ROOM_CONTENT_ID,
            crate::server_pixel_room_appearance::PUBLISH_CHUNK, RemoteRequestEffect::Mutation));
        assert_eq!(negotiate_supported_capabilities(vec!["conversation.read".into()],
            &yichen_contracts::mobile_server_member_capabilities()), vec!["conversation.read"]);
        assert_eq!(Operation::Read.spec().required_capability, "conversation.write");
        assert_eq!(Operation::AppearanceAsset.spec().required_capability, "pixel_room.read");
        assert_eq!(Operation::Receipt.spec().required_capability, "conversation.read");
    }

    #[test]
    fn conversation_roster_is_readonly_and_owner_history_is_never_body_selected() {
        assert_eq!(remote_required_capability(&conversation_request(CONVERSATION_ROSTER_ACTION,RemoteRequestEffect::ReadOnly)),Ok("conversation.read"));
        assert!(roster_owner_history_allowed(ConversationExecutionOrigin::LocalHost,true));
        assert!(!roster_owner_history_allowed(ConversationExecutionOrigin::LocalHost,false));
        assert!(!roster_owner_history_allowed(ConversationExecutionOrigin::Remote,true));
        serde_json::from_value::<ConversationRosterArguments>(json!({"after_actor_id":null,"limit":40})).unwrap();
        for field in ["audience","member_id","source_ref","include_removed"] {
            let mut arguments=json!({});arguments[field]=json!("owner_history");
            assert!(serde_json::from_value::<ConversationRosterArguments>(arguments).is_err());
        }
        assert!(require_effect(RemoteRequestEffect::Mutation,RemoteRequestEffect::ReadOnly).is_err());
    }

    #[test]
    fn guest_ai_relay_actions_use_bound_conversation_grants_and_strict_wire_inputs() {
        for action in [
            CONVERSATION_GUEST_AI_DIRECTORY_ACTION,
            CONVERSATION_GUEST_AI_PULL_ACTION,
        ] {
            assert_eq!(
                remote_required_capability(&conversation_request(
                    action,
                    RemoteRequestEffect::ReadOnly
                )),
                Ok("conversation.read")
            );
        }
        for action in [
            CONVERSATION_GUEST_AI_REGISTER_ACTION,
            CONVERSATION_GUEST_AI_ACK_ACTION,
            CONVERSATION_GUEST_AI_PUBLISH_ACTION,
        ] {
            assert_eq!(
                remote_required_capability(&conversation_request(
                    action,
                    RemoteRequestEffect::Mutation
                )),
                Ok("conversation.write")
            );
        }
        assert_eq!(
            remote_required_capability(&conversation_request(
                CONVERSATION_GUEST_AI_STATUS_ACTION,
                RemoteRequestEffect::Mutation
            )),
            Ok("pixel_room.presence")
        );
        for action in [
            CONVERSATION_GUEST_AI_REGISTER_ACTION,
            CONVERSATION_GUEST_AI_PULL_ACTION,
            CONVERSATION_GUEST_AI_ACK_ACTION,
        ] {
            let spec = mobile_server_guest_operation(action).unwrap();
            let mut invocation = conversation_request(spec.action, spec.effect);
            assert!(ServerContentProfile::Mobile.permits_capability(&invocation.content_id, spec.action));
            invocation.effect = match invocation.effect {
                RemoteRequestEffect::ReadOnly => RemoteRequestEffect::Mutation,
                RemoteRequestEffect::Mutation => RemoteRequestEffect::ReadOnly,
            };
            assert_eq!(remote_required_capability(&invocation), Err("remote.capability_effect_mismatch"));
            assert!(!ServerContentProfile::Mobile.permits_capability(SERVER_PIXEL_ROOM_CONTENT_ID, spec.action));
        }
        let value = json!({"source_workspace_id":"1".repeat(32)});
        serde_json::from_value::<ServerConversationGuestAiPullRequest>(value.clone())
            .unwrap()
            .validate()
            .unwrap();
        for field in ["member_id", "person_id", "device_id", "actor_id", "role_id"] {
            let mut spoofed = value.clone();
            spoofed[field] = json!("2".repeat(32));
            assert!(
                serde_json::from_value::<ServerConversationGuestAiPullRequest>(spoofed).is_err()
            );
        }
        let register = json!({"mutation_id":"3".repeat(32),"source_workspace_id":"1".repeat(32),
            "display_name":"Guest AI","avatar_data_url":null,"enabled":false});
        let input =
            serde_json::from_value::<ServerConversationGuestAiRegisterRequest>(register).unwrap();
        input.validate().unwrap();
        assert!(!input.enabled);
        let directory: ServerConversationGuestAiDirectoryRequest =
            serde_json::from_value(json!({})).unwrap();
        assert_eq!(directory.limit, 32);
    }

    #[test]
    fn local_guest_ai_directory_remains_page_bound_without_host_relay_identity() {
        for origin in [
            ConversationExecutionOrigin::LocalHost,
            ConversationExecutionOrigin::Remote,
        ] {
            assert_eq!(
                authorize_guest_ai_origin(CONVERSATION_GUEST_AI_DIRECTORY_ACTION, origin),
                Ok(())
            );
        }
        for action in [
            CONVERSATION_GUEST_AI_REGISTER_ACTION,
            CONVERSATION_GUEST_AI_PULL_ACTION,
            CONVERSATION_GUEST_AI_ACK_ACTION,
            CONVERSATION_GUEST_AI_PUBLISH_ACTION,
            CONVERSATION_GUEST_AI_STATUS_ACTION,
        ] {
            assert_eq!(
                authorize_guest_ai_origin(action, ConversationExecutionOrigin::LocalHost),
                Err("remote.capability_forbidden")
            );
            assert_eq!(
                authorize_guest_ai_origin(action, ConversationExecutionOrigin::Remote),
                Ok(())
            );
        }
        let request = conversation_request(
            CONVERSATION_GUEST_AI_DIRECTORY_ACTION,
            RemoteRequestEffect::ReadOnly,
        );
        assert_eq!(
            remote_required_capability(&request),
            Ok("conversation.read")
        );
        authorize_content(&request, &session(), &conversation_page()).unwrap();
        let mut unavailable = conversation_page();
        unavailable.fixed_modules[0].availability = WorkspacePageAvailability::Blocked;
        assert_eq!(
            authorize_content(&request, &session(), &unavailable),
            Err("remote.capability_forbidden")
        );
        for field in ["origin", "local_host", "person_id", "device_id"] {
            let mut arguments = json!({});
            arguments[field] = json!(true);
            assert!(
                serde_json::from_value::<ServerConversationGuestAiDirectoryRequest>(arguments)
                    .is_err()
            );
        }
    }

    #[test]
    fn personal_room_actions_use_trusted_workspace_grant_without_entering_server_adapter() {
        for action in [
            "pixel_room.source",
            "pixel_room.activity",
            "pixel_room.world_read",
            "pixel_room.world_write_part",
            "pixel_room.world_upload_abort",
            "pixel_room.image_upload_begin",
            "pixel_room.image_upload_part",
            "pixel_room.image_upload_finish",
            "pixel_room.image_read",
            "pixel_room.image_upload_abort",
        ] {
            let request = WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: "1".repeat(32),
                content_id: "system.pixel_room".to_owned(),
                action: action.to_owned(),
                effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None,
                arguments: json!({}),
            };
            assert_eq!(remote_required_capability(&request), Ok("workspace.read"));
            assert_eq!(
                authorize_content(&request, &session(), &conversation_page()),
                Err("remote.capability_adapter_unavailable")
            );
        }
        assert!(!remote_content_has_adapter("system.pixel_room"));
        let unsupported = WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: "1".repeat(32),
            content_id: "system.pixel_room".to_owned(),
            action: "pixel_room.unsupported".to_owned(),
            effect: RemoteRequestEffect::ReadOnly,
            idempotency_key: None,
            arguments: json!({}),
        };
        assert_eq!(
            remote_required_capability(&unsupported),
            Err("remote.capability_adapter_unavailable")
        );
    }

    #[test]
    fn retired_room_writes_stay_closed_without_a_legacy_pg_world_marker() {
        let mut request = WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: "1".repeat(32),
            content_id: SERVER_PIXEL_ROOM_CONTENT_ID.into(),
            action: String::new(),
            effect: RemoteRequestEffect::Mutation,
            idempotency_key: Some("2".repeat(32)),
            arguments: json!({}),
        };
        for action in [
            PIXEL_ROOM_DOCUMENT_UPDATE_ACTION,
            PIXEL_ROOM_CONTENT_UPSERT_ACTION,
            PIXEL_ROOM_CONTENT_DELETE_ACTION,
            PIXEL_ROOM_CONTENT_MODERATE_ACTION,
            PIXEL_ROOM_PRESENCE_UPDATE_ACTION,
            PIXEL_ROOM_WORLD_WRITE_PART_ACTION,
            PIXEL_ROOM_WORLD_UPLOAD_ABORT_ACTION,
        ] {
            request.action = action.into();
            assert_eq!(
                reject_retired_pixel_room_write(&request),
                Err("remote.pixel_room_world_read_only")
            );
        }
        for action in [
            PIXEL_ROOM_WORLD_READ_ACTION,
            PIXEL_ROOM_WORLD_PRESENCE_LIST_ACTION,
            PIXEL_ROOM_WORLD_PRESENCE_UPDATE_ACTION,
            PIXEL_ROOM_READ_UPDATE_ACTION,
        ] {
            request.action = action.into();
            assert_eq!(reject_retired_pixel_room_write(&request), Ok(()));
        }
    }

    #[test]
    fn asset_operations_cannot_enter_the_generic_capability_adapter() {
        for action in [
            PIXEL_ROOM_ASSET_UPLOAD_BEGIN_OPERATION,
            PIXEL_ROOM_ASSET_UPLOAD_CHUNK_OPERATION,
            PIXEL_ROOM_ASSET_UPLOAD_COMMIT_OPERATION,
            PIXEL_ROOM_ASSET_UPLOAD_ABORT_OPERATION,
            PIXEL_ROOM_ASSET_DESCRIBE_OPERATION,
            PIXEL_ROOM_ASSET_READ_RANGE_OPERATION,
            PIXEL_ROOM_ASSET_DELETE_OPERATION,
        ] {
            let request = WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: "1".repeat(32),
                content_id: SERVER_PIXEL_ROOM_CONTENT_ID.to_owned(),
                action: action.to_owned(),
                effect: RemoteRequestEffect::ReadOnly,
                idempotency_key: None,
                arguments: json!({}),
            };
            assert_eq!(
                reject_pixel_room_resource_from_capability(&request),
                Err("remote.resource_operation_required")
            );
            assert_eq!(
                remote_required_capability(&request),
                Err("remote.capability_operation_unsupported")
            );
        }
    }

    #[test]
    fn conversation_requires_its_fixed_workspace_service_module() {
        authorize_content(
            &conversation_request(CONVERSATION_DIRECTORY_ACTION, RemoteRequestEffect::ReadOnly),
            &session(),
            &conversation_page(),
        )
        .expect("conversation module authorizes its adapter");

        let mut wrong_kind = conversation_page();
        wrong_kind.fixed_modules[0].kind = WorkspaceFixedModuleKind::Forum;
        assert_eq!(
            authorize_content(
                &conversation_request(CONVERSATION_DIRECTORY_ACTION, RemoteRequestEffect::ReadOnly,),
                &session(),
                &wrong_kind,
            ),
            Err("remote.capability_forbidden")
        );
    }

    #[test]
    fn conversation_send_rejects_sender_claims_and_binds_the_mutation_key() {
        assert!(
            serde_json::from_value::<ConversationMessageSendArguments>(json!({
                "mutation_id": "ab".repeat(16),
                "target": {"kind": "public_room"},
                "reply_to_message_id": null,
                "body_text": "hello",
                "author_member_id": "cd".repeat(16)
            }))
            .is_err()
        );
        let idempotency = IdempotencyContext::new(
            "ab".repeat(16),
            "cd".repeat(32),
            "workspace.capability.invoke",
        )
        .expect("idempotency context");
        assert_eq!(
            require_mutation_binding(&"ef".repeat(16), &idempotency),
            Err("remote.idempotency_binding_invalid")
        );
    }

    #[test]
    fn conversation_presence_adapter_accepts_only_bounded_room_projection_fields() {
        let parsed = serde_json::from_value::<ConversationPresenceUpdateArguments>(json!({
            "mutation_id": "ab".repeat(16),
            "presence": {
                "state": "focusing",
                "status_text": "at the desk",
                "pixel_room": {
                    "x_per_mille": 450,
                    "y_per_mille": 680,
                    "activity": "furniture",
                    "furniture_id": "desk"
                },
                "ttl_ms": 60_000
            }
        }))
        .expect("adapter decodes a structured room projection");
        parsed
            .presence
            .expect("presence")
            .validate()
            .expect("bounded presence");

        assert!(
            serde_json::from_value::<ConversationPresenceUpdateArguments>(json!({
                "mutation_id": "ab".repeat(16),
                "presence": {
                    "state": "available",
                    "status_text": "moving",
                    "pixel_room": {
                        "x_per_mille": 450,
                        "y_per_mille": 680,
                        "activity": "moving",
                        "furniture_id": null,
                        "member_id": "cd".repeat(16)
                    },
                    "ttl_ms": 60_000
                }
            }))
            .is_err()
        );
        let out_of_bounds = serde_json::from_value::<ConversationPresenceUpdateArguments>(json!({
            "mutation_id": "ab".repeat(16),
            "presence": {
                "state": "available",
                "status_text": "moving",
                "pixel_room": {
                    "x_per_mille": 931,
                    "y_per_mille": 680,
                    "activity": "moving",
                    "furniture_id": null
                },
                "ttl_ms": 60_000
            }
        }))
        .expect("shape decodes before contract validation");
        assert!(
            out_of_bounds
                .presence
                .expect("presence")
                .validate()
                .is_err()
        );
    }

    #[test]
    fn forum_increment_arguments_reject_unknown_fields() {
        assert!(
            serde_json::from_value::<ForumLatestPostsArguments>(json!({
                "limit": 8,
                "board_id": "1".repeat(32)
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<ForumReplyCreateArguments>(json!({
                "thread_id": "1".repeat(32),
                "body_text": "reply",
                "resource_quotes": []
            }))
            .is_err()
        );
        let parsed = serde_json::from_value::<ForumThreadCreateArguments>(json!({
            "board_id": "1".repeat(32),
            "title": "Tagged topic",
            "body_text": "Body",
            "tag_ids": ["2".repeat(32), "3".repeat(32)]
        }))
        .expect("thread creation accepts explicit tag selection");
        assert_eq!(parsed.tag_ids, vec!["2".repeat(32), "3".repeat(32)]);
        let legacy = serde_json::from_value::<ForumThreadCreateArguments>(json!({
            "board_id": "1".repeat(32),
            "title": "Untagged topic",
            "body_text": "Body"
        }))
        .expect("omitted tag list remains backwards compatible");
        assert!(legacy.tag_ids.is_empty());
    }

    #[test]
    fn forum_adapter_cannot_be_unblocked_by_same_id_component_or_channel() {
        let mut collision = page(WorkspacePageAvailability::Blocked);
        collision.components.push(WorkspaceComponentSlot {
            component_id: SERVER_FORUM_CONTENT_ID.to_owned(),
            required_version: "1.0.0".to_owned(),
            display_name: "collision".to_owned(),
            default_view_id: "collision.view".to_owned(),
            availability: WorkspacePageAvailability::Available,
            service_mode: Some(ComponentServiceMode::WorkspaceService),
        });
        collision.channels.push(WorkspaceChannelDeclaration {
            channel_id: SERVER_FORUM_CONTENT_ID.to_owned(),
            display_name: "collision".to_owned(),
            availability: WorkspacePageAvailability::Available,
            service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
        });
        assert_eq!(
            authorize_content(&request(), &session(), &collision),
            Err("remote.capability_forbidden")
        );
    }

    #[test]
    fn forum_adapter_requires_the_forum_fixed_module_kind() {
        let mut wrong_kind = page(WorkspacePageAvailability::Available);
        wrong_kind.fixed_modules[0].kind = WorkspaceFixedModuleKind::Repository;
        assert_eq!(
            authorize_content(&request(), &session(), &wrong_kind),
            Err("remote.capability_forbidden")
        );
    }

    #[test]
    fn negotiated_capability_names_are_accepted_by_short_session_storage() {
        let mut page = page(WorkspacePageAvailability::Available);
        page.fixed_modules.push(WorkspaceFixedModuleDeclaration {
            module_id: SERVER_CONVERSATION_CONTENT_ID.to_owned(),
            display_name: "Conversation".to_owned(),
            kind: WorkspaceFixedModuleKind::Conversation,
            availability: WorkspacePageAvailability::Available,
            service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
        });
        page.fixed_modules.push(WorkspaceFixedModuleDeclaration {
            module_id: SERVER_PIXEL_ROOM_CONTENT_ID.to_owned(),
            display_name: "Pixel room".to_owned(),
            kind: WorkspaceFixedModuleKind::PixelRoom,
            availability: WorkspacePageAvailability::Available,
            service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
        });
        page.fixed_modules
            .sort_by(|left, right| left.module_id.cmp(&right.module_id));

        for role_kind in [ServerRoleKind::Custom, ServerRoleKind::CoreAdministrator] {
            let capabilities = remote_granted_capabilities(&page, role_kind);
            assert!(
                capabilities
                    .iter()
                    .any(|capability| capability.starts_with("pixel_room."))
            );
            yichen_server::validate_session_capability_scope(&capabilities)
                .expect("adapter capabilities must fit the persisted session grammar");
        }
    }

    #[test]
    fn maximum_legal_forum_post_fits_and_multi_post_pages_trim_with_a_cursor() {
        let thread = ServerForumThreadSummary {
            thread_id: "4".repeat(32),
            board_id: "5".repeat(32),
            title: "topic".to_owned(),
            author_member_id: "6".repeat(32),
            author_display_name: "Member".to_owned(),
            author_role_id: "member".to_owned(),
            author_role_label: "Member".to_owned(),
            state: ServerForumContentState::Visible,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
            reply_count: 1,
            tag_ids: Vec::new(),
            tag_labels: Vec::new(),
        };
        let quote = ServerForumResourceQuote {
            scope: ServerForumResourceScope::ServerWorkspace,
            resource_id: 1,
            title: "😀".repeat(160),
            summary: "😀".repeat(512),
            cited_location: "😀".repeat(256),
            thumbnail_ref: Some("thumb".repeat(25)),
        };
        let post = ServerForumPost {
            post_id: "7".repeat(32),
            thread_id: thread.thread_id.clone(),
            parent_post_id: None,
            quote_post_id: None,
            author_member_id: thread.author_member_id.clone(),
            author_display_name: thread.author_display_name.clone(),
            author_role_id: thread.author_role_id.clone(),
            author_role_label: thread.author_role_label.clone(),
            body_text: "😀".repeat(20_000),
            resource_quotes: vec![quote; 16],
            state: ServerForumContentState::Visible,
            revision: 1,
            created_at_unix_ms: 1,
            edited_at_unix_ms: None,
        };
        post.validate().expect("maximum-size post is legal");
        let mut get_request = request();
        get_request.action = FORUM_THREAD_GET_ACTION.to_owned();

        let one = bounded_thread_get_data(&get_request, thread.clone(), vec![post.clone()], false)
            .expect("one maximum-size post fits the remote result budget");
        assert_eq!(one["posts"].as_array().map(Vec::len), Some(1));
        assert_eq!(one["has_more_posts"], false);
        assert!(one["next_cursor"].is_null());

        let mut second = post;
        second.post_id = "8".repeat(32);
        second.created_at_unix_ms = 2;
        let trimmed =
            bounded_thread_get_data(&get_request, thread, vec![second.clone(), second], false)
                .expect("oversized pages trim at post boundaries");
        assert_eq!(trimmed["posts"].as_array().map(Vec::len), Some(1));
        assert_eq!(trimmed["has_more_posts"], true);
        assert!(trimmed["next_cursor"].is_object());
    }

    #[test]
    fn oversized_conversation_history_trims_oldest_messages_with_a_cursor() {
        let thread_id = "4".repeat(32);
        let messages = (1_u64..=50)
            .map(|sequence| ServerConversationMessage {
                message_id: format!("{sequence:032x}"),
                thread_id: thread_id.clone(),
                author_member_id: "5".repeat(32),
                author_display_name: "Member".to_owned(),
                author_role_id: "member".to_owned(),
                author_role_label: "Member".to_owned(),
                author_role_kind: ServerRoleKind::Member,
                reply_to_message_id: None,
                body_text: "x".repeat(4_000),
                thread_sequence: sequence,
                workspace_event_sequence: sequence,
                created_at_unix_ms: sequence,
            })
            .collect::<Vec<_>>();
        let page = ServerConversationMessagePage {
            thread_id,
            messages,
            next_before_thread_sequence: None,
        };
        page.validate().expect("legal maximum-size messages");
        let request = conversation_request(
            CONVERSATION_MESSAGES_LIST_ACTION,
            RemoteRequestEffect::ReadOnly,
        );
        let result = bounded_framework_conversation_message_result(
            &request, FrameworkMessagePage::Legacy(page), json!({}),
        ).expect("history should trim at message boundaries");
        let trimmed: ServerConversationMessagePage =
            serde_json::from_value(result.data["message_page"].clone()).expect("trimmed page");
        trimmed.validate().expect("trimmed page contract");
        assert!(trimmed.messages.len() < 50);
        assert_eq!(
            trimmed.next_before_thread_sequence,
            trimmed
                .messages
                .first()
                .map(|message| message.thread_sequence)
        );
        assert_eq!(
            trimmed
                .messages
                .last()
                .map(|message| message.thread_sequence),
            Some(50)
        );
    }

    fn history_message(sequence: u64, role: &str, body_text: &str) -> ServerConversationMessage {
        ServerConversationMessage {
            message_id: format!("{sequence:032x}"),
            thread_id: "4".repeat(32),
            author_member_id: "5".repeat(32),
            author_display_name: "Actor".into(),
            author_role_id: role.into(),
            author_role_label: "Actor".into(),
            author_role_kind: ServerRoleKind::Member,
            reply_to_message_id: None,
            body_text: body_text.into(),
            thread_sequence: sequence,
            workspace_event_sequence: sequence,
            created_at_unix_ms: sequence,
        }
    }

    fn content_history_page(
        messages: impl IntoIterator<Item = ServerConversationMessage>,
    ) -> ServerConversationContentMessagePageV1 {
        ServerConversationContentMessagePageV1 {
            version: 1,
            thread_id: "4".repeat(32),
            messages: messages.into_iter().map(|message| ServerConversationContentMessageV1 {
                content: ConversationContentV1::from_legacy_text(&message.message_id, &message.body_text),
                message,
            }).collect(),
            next_before_thread_sequence: None,
        }
    }

    fn content_history_result(
        page: ServerConversationContentMessagePageV1,
        arguments: Value,
        framework: Option<&FrameworkOperation>,
    ) -> WorkspaceRemoteCapabilityInvokeResult {
        let mut request = conversation_request(CONVERSATION_CONTENT_MESSAGES_ACTION, RemoteRequestEffect::ReadOnly);
        request.arguments = arguments;
        let args = serde_json::from_value(request.arguments.clone()).expect("valid list arguments");
        content_adapter::content_messages_result(&request, args, &session(), page, Default::default(), framework)
            .expect("content history response")
    }

    fn observed_run() -> Value {
        json!({
            "run_id": "run", "request_id": "request", "run_handle": "scoped-handle",
            "status": "running", "phase": null, "revision": 1, "terminal": false,
            "interaction": null, "error_code": null, "delivery_status": "pending",
            "progress": {"kind":"status", "text":"", "status":"progress", "phase":"status"},
        })
    }

    #[test]
    fn committed_publication_parts_override_first_only_and_are_scoped_to_the_visible_ai_rows() {
        let page = content_history_page([
            history_message(1, "framework", "first"),
            history_message(2, "guest_framework", "guest"),
            history_message(3, "member", "not a publication"),
        ]);
        let ids: Vec<_> = page.messages.iter().map(|m| m.message.message_id.clone()).collect();
        let committed: yichen_server::ConversationMessageParts = ids.iter().cloned()
            .chain(std::iter::once("f".repeat(32)))
            .enumerate().map(|(i,id)| (id,yichen_server::ConversationMessagePart {
                response_id: format!("{:032x}", i + 1), response_ordinal: 0,
                response_segment_count: 2, response_delivery_status: "delivered".into(),
            })).collect();
        let request = conversation_request(CONVERSATION_CONTENT_MESSAGES_ACTION, RemoteRequestEffect::ReadOnly);
        let result = bounded_framework_conversation_message_result(
            &request, FrameworkMessagePage::ContentV1(page, committed),
            json!({"message_parts":{(ids[0].clone()):{
                "response_id":"from-sidecar","response_ordinal":0,"response_segment_count":1
            }}}),
        ).expect("parts overlay");
        let parts = &result.data["message_parts"];
        assert_eq!(parts.as_object().unwrap().len(), 2);
        assert_eq!(parts[&ids[0]]["response_segment_count"], 2);
        assert_eq!(parts[&ids[1]]["response_id"], format!("{:032x}", 2));
    }

    #[test]
    fn conversation_delivery_parts_v1_are_scoped_and_keep_the_strict_page() {
        let mut page = content_history_page([
            history_message(1, "framework", "first"),
            history_message(2, "framework", "second"),
            history_message(3, "member", "a reply"),
            history_message(4, "framework", "malformed observation"),
        ]);
        let image = &mut page.messages[0];
        image.content = serde_json::from_value(json!({
            "version": 1, "parts": [
                {"kind":"text", "part_id":"opening", "text":"first"},
                {"kind":"attachment", "part_id":"image", "attachment":{
                    "media_ref":{
                        "version":1, "media_id":"a".repeat(32), "sha256":"b".repeat(64),
                        "byte_length":100, "mime_type":"image/png", "width":10, "height":10, "animated":false,
                    },
                    "display_name":"image.png", "metadata":{},
                }},
            ],
        })).expect("typed image message");
        image.message.body_text = image.content.legacy_body();
        image.validate().expect("image and summary agree");
        let ids = page.messages.iter().map(|row| row.message.message_id.clone()).collect::<Vec<_>>();
        page.messages[1].message.reply_to_message_id = Some(ids[0].clone());
        let unknown = json!({
            "response_id":"split", "response_ordinal":0, "response_segment_count":2,
            "response_delivery_status":"publication_uncertain",
            "response_error_code":"framework.history_write_failed",
        });
        let mut second = unknown.clone();
        second["response_ordinal"] = json!(1);
        let mut untrusted = unknown.clone();
        untrusted["content"] = json!({"private":"not part of the projection"});
        untrusted["body_text"] = json!("not the original summary");
        untrusted["message_id"] = json!("9".repeat(32));
        let mut malformed = unknown.clone();
        malformed["response_error_code"] = json!({"private":"not a scalar error code"});
        let run = observed_run();
        let observed = json!({
            "framework_runs": [run], "runs_next_cursor":9, "run_request_ids":["request"],
            "unrelated_observation": {"private":true},
            "message_parts":{
                (ids[0].clone()):untrusted, (ids[1].clone()):second,
                (ids[2].clone()):unknown, (ids[3].clone()):malformed, ("a".repeat(32)):unknown,
            },
        });
        let expected_parts = json!({(ids[0].clone()):unknown, (ids[1].clone()):second});
        let thread = page.thread_id.clone();
        let framework: FrameworkOperation = Arc::new(move |action, payload| {
            assert_eq!(action, "framework.runs.observe");
            assert_eq!(payload["workspace_id"], session().workspace_id());
            assert_eq!(payload["account_id"], session().member_id());
            assert_eq!(payload["conversation_id"], thread);
            assert_eq!(payload["transport"], "server");
            assert_eq!(payload["include_runs"], true);
            assert_eq!(payload["message_ids"], json!(ids));
            assert_eq!(payload["request_ids"], json!(ids));
            Ok(observed.clone())
        });
        let data = content_history_result(
            page.clone(), json!({"thread_id":page.thread_id}), Some(&framework),
        ).data;
        assert_eq!(data["message_parts"], expected_parts);
        assert!(data.get("message_page").is_none());
        assert!(data.get("unrelated_observation").is_none());
        assert_eq!(data["framework_runs"], json!([run]));
        assert_eq!(data["runs_next_cursor"], 9);
        assert_eq!(data["run_request_ids"], json!(["request"]));
        assert_eq!(data["content_message_page"], serde_json::to_value(&page).unwrap());
        let parsed: ServerConversationContentMessagePageV1 =
            serde_json::from_value(data["content_message_page"].clone()).expect("strict V1 DTO");
        assert_eq!(parsed, page);
    }

    #[test]
    fn conversation_delivery_parts_v1_trim_with_budget_and_cursor() {
        let body = "\u{9577}".repeat(4_000);
        let page = content_history_page((1..=6).map(|sequence| history_message(sequence, "framework", &body)));
        for row in &page.messages {
            row.validate().expect("legal long content message");
        }
        let mut observed = json!({"framework_runs":[observed_run()]});
        let mut without_parts = observed.clone();
        without_parts["content_message_page"] = serde_json::to_value(&page).unwrap();
        let bytes = serde_json::to_vec(&without_parts).unwrap().len();
        let padding = WORKSPACE_REMOTE_CAPABILITY_MAX_RESULT_BYTES.checked_sub(bytes).unwrap();
        // The same untrimmed page would fit exactly without the delivery observations.
        observed["framework_runs"][0]["progress"]["text"] = json!("x".repeat(padding));
        let parts = page.messages.iter().enumerate().map(|(ordinal, row)| {
            (row.message.message_id.clone(), json!({
                "response_id":"split", "response_ordinal":ordinal, "response_segment_count":6,
            }))
        }).collect::<Map<String, Value>>();
        let with_observed_parts = |parts: Map<String, Value>| {
            let mut observed = observed.clone();
            observed["message_parts"] = Value::Object(parts);
            let framework: FrameworkOperation = Arc::new(move |_, _| Ok(observed.clone()));
            content_history_result(
                page.clone(), json!({"thread_id":page.thread_id}), Some(&framework),
            ).data
        };
        let data = with_observed_parts(parts.clone());
        let trimmed: ServerConversationContentMessagePageV1 =
            serde_json::from_value(data["content_message_page"].clone()).expect("trimmed V1 page");
        assert_eq!(&trimmed.messages[..], &page.messages[1..]);
        assert_eq!(trimmed.next_before_thread_sequence, Some(2));
        let retained = data["message_parts"].as_object().expect("parts for retained rows");
        assert_eq!(retained.len(), trimmed.messages.len());
        assert!(!retained.contains_key(&page.messages[0].message.message_id));
        for row in &trimmed.messages {
            assert_eq!(
                retained[&row.message.message_id]["response_ordinal"],
                row.message.thread_sequence - 1,
            );
        }
        let dropped_id = &page.messages[0].message.message_id;
        let only_dropped = parts.into_iter().filter(|(id, _)| id == dropped_id).collect();
        let absent = with_observed_parts(only_dropped);
        assert!(absent.get("message_parts").is_none());
        assert_eq!(absent["content_message_page"], data["content_message_page"]);
    }

    #[test]
    fn conversation_delivery_parts_v1_are_optional_and_absent_in_runs_only() {
        let mut page = content_history_page([history_message(5, "framework", "saved text")]);
        page.next_before_thread_sequence = Some(5);
        let older: FrameworkOperation = Arc::new(|_, payload| {
            assert_eq!(payload["include_runs"], false);
            Ok(json!({}))
        });
        let data = content_history_result(
            page.clone(), json!({"thread_id":page.thread_id, "before_thread_sequence":6}), Some(&older),
        ).data;
        assert!(data.get("message_parts").is_none());
        assert_eq!(data["content_message_page"], serde_json::to_value(&page).unwrap());

        let id = page.messages[0].message.message_id.clone();
        let runs_only: FrameworkOperation = Arc::new(move |_, payload| {
            assert_eq!(payload["message_ids"], json!([]));
            assert_eq!(payload["request_ids"], json!(["request"]));
            assert_eq!(payload["run_cursor"], 8);
            Ok(json!({
                "framework_runs":[observed_run()], "runs_next_cursor":7, "run_request_ids":["request"],
                "message_parts":{(id.clone()):{
                    "response_id":"off-page", "response_ordinal":0, "response_segment_count":1,
                }},
            }))
        });
        let data = content_history_result(
            page, json!({"thread_id":"4".repeat(32), "run_cursor":8, "run_request_ids":["request"]}),
            Some(&runs_only),
        ).data;
        assert!(data.get("message_parts").is_none());
        assert_eq!(data["content_message_page"]["messages"], json!([]));
        assert!(data["content_message_page"]["next_before_thread_sequence"].is_null());
        assert_eq!(data["framework_runs"], json!([observed_run()]));
        assert_eq!(data["runs_next_cursor"], 7);
        assert_eq!(data["run_request_ids"], json!(["request"]));
    }

    #[test]
    fn conversation_delivery_parts_legacy_remain_inline() {
        let framework = history_message(1, "framework", "framework text");
        let member = history_message(2, "member", "member text");
        let page = ServerConversationMessagePage {
            thread_id: framework.thread_id.clone(),
            messages: vec![framework.clone(), member.clone()],
            next_before_thread_sequence: Some(1),
        };
        let part = json!({
            "response_id":"reply", "response_ordinal":0, "response_segment_count":1,
            "response_delivery_status":"delivered", "response_error_code":null,
            "body_text":"should not replace the body",
        });
        let request = conversation_request(CONVERSATION_MESSAGES_LIST_ACTION, RemoteRequestEffect::ReadOnly);
        let data = bounded_framework_conversation_message_result(
            &request, FrameworkMessagePage::Legacy(page),
            json!({"message_parts":{(framework.message_id):part, (member.message_id.clone()):part}}),
        ).expect("legacy history response").data;
        assert!(data.get("message_parts").is_none());
        assert!(data.get("content_message_page").is_none());
        assert_eq!(data["message_page"]["next_before_thread_sequence"], 1);
        let rows = &data["message_page"]["messages"];
        assert_eq!(rows[0]["body_text"], framework.body_text);
        assert_eq!(rows[0]["response_id"], "reply");
        assert_eq!(rows[0]["response_delivery_status"], "delivered");
        assert_eq!(rows[0].get("response_error_code"), Some(&Value::Null));
        assert_eq!(rows[1], serde_json::to_value(member).unwrap());
    }

    #[test]
    fn framework_run_controls_require_conversation_write_and_history_pagination_is_scoped() {
        for action in [
            "conversation.framework_respond",
            "conversation.framework_cancel",
        ] {
            let request = conversation_request(action, RemoteRequestEffect::Mutation);
            assert_eq!(
                remote_required_capability(&request),
                Ok("conversation.write")
            );
        }
        assert!(
            serde_json::from_value::<ConversationMessagesListArguments>(json!({
                "thread_id": "a".repeat(32), "run_cursor": 40, "run_request_ids": ["request"]
            }))
            .is_ok()
        );
        assert!(
            serde_json::from_value::<ConversationMessagesListArguments>(json!({
                "thread_id": "a".repeat(32), "run_cursor": 40, "account_id": "forged"
            }))
            .is_err()
        );
    }
}
