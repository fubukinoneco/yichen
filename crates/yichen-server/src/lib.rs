#![forbid(unsafe_code)]

mod access_policy;
mod account;
mod authorization;
mod conversation;
mod live_conversation;
mod forum;
mod health;
mod initialization;
mod membership;
mod monitor;
mod pixel_room;
mod policy;
mod registration;
mod replay;
mod repository;
mod service_gateway;
mod session;
mod store;
mod workspace_page;
mod workspace_liveness;
pub use workspace_liveness::{
    WORKSPACE_DISCONNECT_GRACE_MS, WorkspaceLivenessError,
    workspace_connected_member_ids, workspace_connection_is_live,
};

pub use authorization::{
    PostgresServerAuthorizationStore, ServerAuthorizationActor, ServerAuthorizationCatalog,
    ServerAuthorizationError, ServerAuthorizationMigrationMapping, ServerAuthorizationMigrationPlan,
    ServerFileAuthorizationTarget, ServerFileRootDefinition, ServerPermissionDefinition, ServerPublishedRootsUpdate,
    ServerSharedBaseline, SharedMemberContext, TrustedLocalOwnerContext, ServerAuthorizedEffectError,
};
pub use account::{
    PostgresServerAccountStore, ServerAccountError, ServerAccountErrorKind, ServerAccountLogin,
};
pub use conversation::{
    ConversationMessagePart, ConversationMessageParts,
    ConversationSessionMutationOutcome,
    FrameworkConversationActor, FrameworkConversationIngress, PostgresConversationStore,
    ServerConversationError, ServerConversationErrorKind, ServerConversationGroupAuthority,
    PersonalConversationHostBinding, PersonalConversationPrincipal, PersonalConversationAdmission,
    PersonalConversationActorKind, PersonalConversationAuthor, PersonalConversationMessage,
    PersonalConversationPublish, PersonalConversationReceipt, PersonalConversationContact,
    PersonalConversationContentPublishV1,PersonalConversationContentMessageV1,
    PersonalConversationContentHistoryV1,PersonalConversationContentReceiptV1,NativeConversationMediaAuthorization,
    PersonalConversationPresentationCapabilitiesV1,PersonalConversationPresentationHistoryV1,
    PersonalConversationFilePublishV1,PersonalConversationFileReceiptV1,
    DirectAiTarget,DirectAiReadiness,
    RemoteHumanDisplayCacheKind,RemoteHumanDisplayCacheKey,RemoteHumanDisplayCacheSnapshot,
    RemoteHumanDisplayCacheMetadata,RemoteHumanDisplayCacheEntry,
    PersonalConversationDirectory, PersonalConversationHistory, PersonalConversationProfilePublish,
    PersonalConversationProfileRegistered, PersonalConversationProfile, PersonalConversationRosterProfile, PersonalConversationScope,
    PersonalConversationEventActor, PersonalConversationEventThread, PersonalConversationEvent,
    PersonalConversationEvents, PersonalConversationNativeEvent, PersonalConversationIssuedEventSource,
    PersonalConversationAcknowledged, PersonalConversationAccepting,
    PersonalConversationAiPublish, PersonalConversationPublicationReceipt, PersonalConversationAiReceipt,
    PdiConversationServerBinding, PdiConversationNativeAuthor,
    PersonalConversationParticipantRef, PersonalConversationParticipant,
    PersonalConversationParticipantsPage, PersonalConversationGroupSummary,
    PersonalConversationGroupsPage, PersonalConversationGroupMembersPage,
    PersonalConversationGroupCreate, PersonalConversationGroupDissolve,
    PersonalConversationGroupReceipt, PersonalConversationGroupAuthority,
};
pub use forum::{PostgresForumStore, ServerForumError, ServerForumErrorKind};
pub use health::{
    PostgresServerSelfCheckStore, ServerDatabaseSelfCheckReport, ServerDatabaseSelfCheckState,
    ServerHealthCoordinator, ServerHealthError, ServerHealthErrorKind, ServerHealthEvaluation,
    ServerHealthObservation, ServerRecoveryAttempt, server_health_migration_target_version,
    server_monitor_warning_counts,
};
pub use initialization::{
    SERVER_LICENSE_FILE, SERVER_RUNTIME_DESCRIPTOR_FILE, SERVER_SIGNING_MATERIAL_FILE,
    ServerInitializationError, ServerInitializationErrorKind, ServerInitializationRecoveryBinding,
    ServerInitializationRequest, ServerInitializationResult, ServerInitializationService,
    TLS_PRIVATE_MATERIAL_FILE, VerifiedServerRuntimeBinding, recover_interrupted_server_activation,
    reissue_server_license_candidates, reissue_server_license_display_name,
    verify_server_database_license_binding, verify_server_runtime_binding,
    verify_server_runtime_binding_in_store,
};
pub use membership::{
    PostgresMembershipStore, ServerMemberDeviceRecord, ServerMemberDeviceStatus,
    ServerMemberProfileRecord, ServerMemberRecord, ServerMembershipError,
    ServerMembershipErrorKind, ServerMembershipService, create_member_card,
    create_member_card_for_devices, verify_member_card,
};
pub use monitor::{
    PostgresServerMonitorStore, ServerMonitorDeviceRecord, ServerMonitorError,
    ServerMonitorErrorKind, ServerMonitorMemberRecord, ServerMonitorSnapshot, ServerMonitorWarning,
    ServerMonitorWarningKind,
};
pub use pixel_room::{
    ServerPixelRoomStoredBeichenPosition,
    PixelRoomPublishedWorld, PostgresPixelRoomStore, ServerPixelRoomBeichenPresenceUpdate, ServerPixelRoomError,
    ServerPixelRoomErrorKind, ServerPixelRoomSystemPresenceUpdateResult,
    ServerPixelRoomPublicationBinding,
    collect_pixel_room_world_asset_refs, merge_pixel_room_published_shared_fields,
    initial_pixel_room_beichen_position, resolve_pixel_room_beichen_position,
    validate_pixel_room_beichen_position, PixelRoomBeichenReservationError,
    compute_pixel_ai_appearance_version, validate_pixel_ai_appearance,
    compute_personal_pixel_ai_appearance_version, validate_personal_pixel_ai_appearance,
    PIXEL_AI_APPEARANCE_MAX_BYTES, PIXEL_AI_APPEARANCE_MAX_ASSETS,
    validate_pixel_room_shared_world_structure, validate_pixel_room_world_document,
};
pub use policy::{PostgresPolicyStore, ServerPolicyError, ServerPolicyErrorKind};
pub use registration::{
    PostgresRegistrationStore, RateLimitDecision, RegistrationApplicationRecord,
    RegistrationRateLimitConfig, RegistrationRateLimiter, RegistrationSecurityEventKind,
    RegistrationSecurityEventRecord, ServerEntrySecretHashAlgorithm, ServerEntrySecretRecord,
    ServerRegistrationError, ServerRegistrationErrorKind, ServerRegistrationGateway,
};
pub use repository::{
    PostgresServerRepositoryStore, ServerRepositoryError, ServerRepositoryErrorKind,
    ServerRepositoryOwnerContext, joined_server_repository_id,
};
pub use service_gateway::{
    PostgresWorkspaceServiceStore, WorkspaceServiceError, WorkspaceServiceErrorKind,
};
pub use session::{
    AuthenticatedServerSession, PostgresSessionStore, ServerSessionError, ServerSessionErrorKind, ServerSessionService,
    ShortSessionRecord, VerifiedServerHandshake, WorkspacePublicKeyRecord,
    ServerDeviceConnectionKey, ServerDeviceConnectionState, ServerDeviceConnectionObservation,
    validate_session_capability_scope,
};
pub use store::{
    PostgresServerStore, ServerOwnerRecord, ServerStoreError, ServerStoreErrorKind,
    ServerWorkspaceRecord, ServerWorkspaceState, server_migration_set,
};
pub use workspace_page::{
    PostgresServerWorkspacePageStore, ServerWorkspaceContentCatalog, ServerWorkspaceContentExport,
    ServerWorkspacePageError, ServerWorkspacePageErrorKind, ServerWorkspacePageRequest,
};
