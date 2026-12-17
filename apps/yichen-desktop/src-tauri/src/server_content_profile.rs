use yichen_contracts::{
    RemoteRequestEffect, TransferActor, TransferDirection, TransferResourceRequest,
    UnifiedTransferDescriptor, WorkspaceFixedModuleKind, WorkspaceModuleServiceMode,
    WorkspacePageAvailability, WorkspacePageDeclaration,
};
use yichen_identity::DeviceType;
use yichen_transfer::CanonicalTransferPurpose;

use crate::remote_capability_adapter as capability;

/// A registered device signal selects a projection, never an authorization grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ServerContentProfile {
    Standard,
    Mobile,
}

impl ServerContentProfile {
    pub(crate) fn for_device(device_type: DeviceType) -> Self {
        match device_type {
            DeviceType::Phone | DeviceType::Tablet => Self::Mobile,
            DeviceType::Desktop | DeviceType::Laptop | DeviceType::Server => Self::Standard,
        }
    }

    pub(crate) fn is_mobile(self) -> bool {
        self == Self::Mobile
    }

    /// Keep the original pixel ACL only inside the host for exact appearance
    /// operations. It is removed before either page response reaches the wire.
    pub(crate) fn restrict_authorization_page(self, page: &mut WorkspacePageDeclaration) {
        if !self.is_mobile() {
            return;
        }
        page.fixed_modules.retain(|module| {
            matches!(
                (module.module_id.as_str(), module.kind),
                (
                    capability::SERVER_CONVERSATION_CONTENT_ID,
                    WorkspaceFixedModuleKind::Conversation
                ) | (
                    capability::SERVER_PIXEL_ROOM_CONTENT_ID,
                    WorkspaceFixedModuleKind::PixelRoom
                )
            ) && module.availability == WorkspacePageAvailability::Available
                && module.service_mode == Some(WorkspaceModuleServiceMode::WorkspaceService)
        });
        page.components.clear();
        page.channels.clear();
        page.missing_components.clear();
    }

    pub(crate) fn project_page(self, page: &mut WorkspacePageDeclaration) {
        self.restrict_authorization_page(page);
        if self.is_mobile() {
            page.fixed_modules
                .retain(|module| module.module_id == capability::SERVER_CONVERSATION_CONTENT_ID);
        }
    }

    pub(crate) fn restrict_capabilities(self, capabilities: &mut Vec<String>) {
        if self.is_mobile() {
            capabilities.retain(|capability| {
                matches!(
                    capability.as_str(),
                    "workspace.read"
                        | "workspace.page.read"
                        | "workspace.membership.leave"
                        | "conversation.read"
                        | "conversation.write"
                        | "conversation.presence"
                        | "pixel_room.read"
                        | "pixel_room.asset.read"
                        | "pixel_room.appearance.write"
                )
            });
        }
    }

    pub(crate) fn permits_capability(self, content: &str, action: &str) -> bool {
        !self.is_mobile()
            || yichen_contracts::mobile_server_member_operation(action).is_some_and(|spec| {
                spec.kind == yichen_contracts::MobileOperationKind::Capability
                    && spec.content_id == content
            })
            || yichen_contracts::mobile_conversation_content_operation(action).is_some_and(|spec|spec.content_id==content)
            || yichen_contracts::mobile_conversation_file_operation(action).is_some_and(|spec|spec.content_id==content)
            || yichen_contracts::mobile_server_guest_operation(action)
                .is_some_and(|spec| spec.content_id == content)
    }

    pub(crate) fn permits_resource(
        self,
        content: &str,
        operation: &str,
        effect: RemoteRequestEffect,
    ) -> bool {
        !self.is_mobile()
            || yichen_contracts::mobile_server_member_operation(operation).is_some_and(|spec| {
                spec.kind == yichen_contracts::MobileOperationKind::Resource
                    && spec.content_id == content && spec.effect == effect
            })
            || content == capability::SERVER_PIXEL_ROOM_CONTENT_ID
                && effect == RemoteRequestEffect::ReadOnly
                && crate::personal_pixel_room::is_personal_appearance_read(operation)
    }

    pub(crate) fn permits_transfer_resource(self, resource: &TransferResourceRequest) -> bool {
        !self.is_mobile()
            || matches!(
                resource,
                TransferResourceRequest::AppearanceDownload { .. }
                    | TransferResourceRequest::AppearanceUpload { .. }
                    | TransferResourceRequest::PersonalAppearanceDownload { .. }
                    | TransferResourceRequest::ConversationMediaDownload {..}
                    | TransferResourceRequest::ConversationMediaUpload {..}
            )
    }

    pub(crate) fn permits_transfer_task(
        self,
        descriptor: &UnifiedTransferDescriptor,
        purpose: Option<&CanonicalTransferPurpose>,
        actor: &TransferActor,
        viewer: &TransferActor,
    ) -> bool {
        if !self.is_mobile() {
            return true;
        }
        if actor != viewer {
            return false;
        }
        match purpose {
            Some(CanonicalTransferPurpose::PersonalAppearance(binding)) => {
                binding.validate_task(descriptor, actor).is_ok()
            }
            Some(CanonicalTransferPurpose::ConversationMedia(binding))=>binding.validate_task(descriptor,actor).is_ok(),
            None => match descriptor.direction {
                TransferDirection::Download => descriptor.source.domain == "pixel.appearance",
                TransferDirection::Upload => {
                    descriptor.source.domain == "pixel.appearance"
                        && descriptor.sink.domain == "pixel.appearance"
                }
                TransferDirection::LocalCopy | TransferDirection::DeviceCopy => false,
            },
            _ => false,
        }
    }

    pub(crate) fn project_presence(
        self,
        presence: &mut Option<yichen_contracts::ServerConversationPresence>,
    ) {
        if self.is_mobile()
            && let Some(presence) = presence
        {
            presence.pixel_room = None;
        }
    }

    pub(crate) fn permits_presence(
        self,
        presence: &Option<yichen_contracts::ServerConversationPresenceDraft>,
    ) -> bool {
        !self.is_mobile()
            || presence
                .as_ref()
                .is_none_or(|presence| presence.pixel_room.is_none())
    }
}

#[cfg(test)]
mod mobile_content_profile_tests {
    use super::*;
    use yichen_contracts::*;

    fn page() -> WorkspacePageDeclaration {
        serde_json::from_value(serde_json::json!({"schema_version":WORKSPACE_PAGE_SCHEMA_VERSION,
            "workspace_id":"server-workspace","display_name":"Server","kind":"server",
            "fixed_modules":[
                {"module_id":"server.conversation","display_name":"Conversation","kind":"conversation","availability":"available","service_mode":"workspace_service"},
                {"module_id":"server.pixel_room","display_name":"Pixel","kind":"pixel_room","availability":"available","service_mode":"workspace_service"},
                {"module_id":"server.forum","display_name":"Forum","kind":"forum","availability":"available","service_mode":"workspace_service"}],
            "components":[{"component_id":"example.tool","display_name":"Tool","required_version":"1","default_view_id":"example.main","availability":"available","service_mode":"workspace_service"}],
            "channels":[{"channel_id":"channel","display_name":"Channel","availability":"available","service_mode":"workspace_service"}],
            "missing_components":[{"component_id":"example.missing","required_version":"1","reason":"missing"}]})).unwrap()
    }

    #[test]
    fn mobile_content_profile_uses_only_registered_phone_or_tablet_signal() {
        for device in [DeviceType::Phone, DeviceType::Tablet] {
            assert_eq!(
                ServerContentProfile::for_device(device),
                ServerContentProfile::Mobile
            );
        }
        for device in [DeviceType::Desktop, DeviceType::Laptop, DeviceType::Server] {
            let profile = ServerContentProfile::for_device(device);
            assert_eq!(profile, ServerContentProfile::Standard);
            let mut actual = page();
            let original = actual.clone();
            profile.project_page(&mut actual);
            assert_eq!(actual, original);
            assert!(profile.permits_capability("server.pixel_room", "pixel_room.world_read"));
        }
    }

    #[test]
    fn mobile_content_profile_projects_only_original_available_conversation_without_widening_acl() {
        let profile = ServerContentProfile::Mobile;
        let mut raw = page();
        profile.restrict_authorization_page(&mut raw);
        assert_eq!(raw.fixed_modules.len(), 2);
        assert!(
            raw.components.is_empty()
                && raw.channels.is_empty()
                && raw.missing_components.is_empty()
        );
        let mut capabilities =
            capability::remote_granted_capabilities(&raw, ServerRoleKind::Member);
        let before = capabilities.clone();
        profile.restrict_capabilities(&mut capabilities);
        assert!(capabilities.iter().all(|value| before.contains(value)));
        assert!(capabilities.contains(&"pixel_room.read".to_owned()));
        assert!(!capabilities.contains(&"pixel_room.presence".to_owned()));
        profile.project_page(&mut raw);
        assert_eq!(raw.fixed_modules.len(), 1);
        assert_eq!(raw.fixed_modules[0].module_id, "server.conversation");
        raw.fixed_modules[0].availability = WorkspacePageAvailability::Blocked;
        profile.project_page(&mut raw);
        assert!(raw.fixed_modules.is_empty());
        let mut absent = Vec::new();
        profile.restrict_capabilities(&mut absent);
        assert!(absent.is_empty());
    }

    #[test]
    fn mobile_content_profile_cannot_reuse_pixel_read_for_world_map_files_or_component_actions() {
        let profile = ServerContentProfile::Mobile;
        for action in [
            capability::CONVERSATION_DIRECTORY_ACTION,
            capability::CONVERSATION_ROSTER_ACTION,
            capability::CONVERSATION_GUEST_AI_DIRECTORY_ACTION,
            capability::CONVERSATION_THREAD_MEMBERS_ACTION,
            capability::CONVERSATION_MESSAGE_SEND_ACTION,
            capability::CONVERSATION_MESSAGE_RECEIPT_ACTION,
            capability::CONVERSATION_READ_UPDATE_ACTION,
            capability::CONVERSATION_PRESENCE_UPDATE_ACTION,
            CONVERSATION_GUEST_AI_REGISTER_ACTION,
            CONVERSATION_GUEST_AI_PULL_ACTION,
            CONVERSATION_GUEST_AI_ACK_ACTION,
            CONVERSATION_GUEST_MEDIA_CAPABILITIES_ACTION,
            CONVERSATION_GUEST_MEDIA_SOURCE_ACTION,
            CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION,
            CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION,
            "conversation.live_poll",
            "conversation.framework_respond",
        ] {
            assert!(
                profile.permits_capability("server.conversation", action),
                "{action}"
            );
        }
        for (content, action) in [
            ("server.pixel_room", "pixel_room.world_read"),
            ("server.pixel_room", "pixel_room.map_write_part"),
            ("server.pixel_room", "pixel_room.world_presence_update"),
            ("server.forum", "forum.thread_get"),
            ("example.tool", "component.invoke"),
            ("framework.beichen", "framework.send"),
            ("server.conversation", "conversation.guest_ai_publish"),
            ("server.conversation", "conversation.guest_ai_status"),
            ("server.conversation", "conversation.group_manage_list"),
            ("server.conversation", "conversation.group_manage_dissolve"),
            ("server.conversation", capability::CONVERSATION_GROUP_CREATE_ACTION),
            ("server.conversation", capability::CONVERSATION_GROUP_DISSOLVE_ACTION),
        ] {
            assert!(
                !profile.permits_capability(content, action),
                "{content}:{action}"
            );
        }
        for action in [capability::CONVERSATION_GROUP_CREATE_ACTION,capability::CONVERSATION_GROUP_DISSOLVE_ACTION]{
            assert!(ServerContentProfile::Standard.permits_capability("server.conversation",action));
        }
        for operation in [
            crate::server_pixel_room_appearance::DESCRIBE,
            crate::server_pixel_room_appearance::MANIFEST_READ,
            crate::server_pixel_room_appearance::ASSET_READ,
            crate::server_pixel_room_appearance::OWN_PROBE,
            crate::personal_pixel_room::PERSONAL_DESCRIBE,
            crate::personal_pixel_room::PERSONAL_MANIFEST_READ,
            crate::personal_pixel_room::PERSONAL_ASSET_READ,
        ] {
            assert!(profile.permits_resource(
                "server.pixel_room",
                operation,
                RemoteRequestEffect::ReadOnly
            ));
            assert!(!profile.permits_resource(
                "server.pixel_room",
                operation,
                RemoteRequestEffect::Mutation
            ));
            assert!(!profile.permits_resource(
                "server.local_files",
                operation,
                RemoteRequestEffect::ReadOnly
            ));
        }
        for operation in [
            "pixel_room.asset.read_range",
            "pixel_room.asset.describe",
            "pixel_room.world_read",
            "pixel_room.appearance.publish_part",
            "pixel_room.appearance.asset.write",
        ] {
            assert!(!profile.permits_resource(
                "server.pixel_room",
                operation,
                RemoteRequestEffect::ReadOnly
            ));
        }
    }

    #[test]
    fn mobile_content_profile_keeps_only_the_original_own_appearance_manifest_upload_commit_chain()
    {
        let profile = ServerContentProfile::Mobile;
        for operation in [
            crate::server_pixel_room_appearance::PUBLISH_PART,
            crate::server_pixel_room_appearance::PUBLISH_COMMIT,
        ] {
            assert!(profile.permits_resource(
                "server.pixel_room",
                operation,
                RemoteRequestEffect::Mutation
            ));
            assert!(!profile.permits_resource(
                "server.pixel_room",
                operation,
                RemoteRequestEffect::ReadOnly
            ));
            assert!(!profile.permits_resource(
                "server.local_files",
                operation,
                RemoteRequestEffect::Mutation
            ));
        }
        for operation in [
            crate::server_pixel_room_appearance::PUBLISH_CHUNK,
            "pixel_room.appearance.publish.unknown",
            "pixel_room.asset.upload.begin",
            "pixel_room.world_write_part",
            "pixel_room.map_write_part",
        ] {
            assert!(!profile.permits_resource(
                "server.pixel_room",
                operation,
                RemoteRequestEffect::Mutation
            ));
            assert!(!profile.permits_resource(
                "server.pixel_room",
                operation,
                RemoteRequestEffect::ReadOnly
            ));
        }
    }

    fn actor() -> TransferActor {
        TransferActor::ServerMember {
            member_id: "member".into(),
            device_id: "device".into(),
        }
    }

    fn descriptor() -> UnifiedTransferDescriptor {
        UnifiedTransferDescriptor {
            identity: UnifiedTransferIdentity {
                protocol_version: UNIFIED_TRANSFER_PROTOCOL_VERSION,
                source_id: "source".into(),
                transfer_id: "transfer".into(),
                idempotency_key: "operation".into(),
            },
            direction: TransferDirection::Download,
            source: TransferObjectRef {
                domain: "pixel.appearance".into(),
                object_id: "appearance".into(),
                version: "f".repeat(64),
                binding_generation: 1,
            },
            sink: TransferObjectRef {
                domain: "pixel.appearance".into(),
                object_id: "receiver".into(),
                version: "f".repeat(64),
                binding_generation: 1,
            },
            total_bytes: 16,
            chunk_bytes: TRANSFER_CHUNK_BYTES,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256,
            expected_sha256: Some("f".repeat(64)),
        }
    }

    #[test]
    fn mobile_content_profile_filters_query_queue_receipt_and_binary_to_owned_appearance_purposes()
    {
        let profile = ServerContentProfile::Mobile;
        let actor = actor();
        let mut task = descriptor();
        assert!(profile.permits_transfer_task(&task, None, &actor, &actor));
        for direction in [TransferDirection::LocalCopy, TransferDirection::DeviceCopy] {
            let mut copy = task.clone();
            copy.direction = direction;
            assert!(!profile.permits_transfer_task(&copy, None, &actor, &actor));
        }
        assert!(!profile.permits_transfer_task(
            &task,
            None,
            &actor,
            &TransferActor::ServerMember {
                member_id: "other".into(),
                device_id: "device".into()
            }
        ));
        task.source.domain = "system.local_file_manager".into();
        assert!(!profile.permits_transfer_task(&task, None, &actor, &actor));
        task = descriptor();
        let component = CanonicalTransferPurpose::ComponentAssetUpload(
            yichen_transfer::ComponentAssetBinding {
                contract_version: 1,
                host_owner_person_id: "host".into(),
                host_personal_workspace_id: "workspace".into(),
                component_id: "example.tool".into(),
                originating_instance_id: "instance".into(),
                asset_id: "asset".into(),
            },
        );
        assert!(!profile.permits_transfer_task(&task, Some(&component), &actor, &actor));
        let binding = PersonalAppearanceTransferBinding {
            host_source_ref: PdiHostSourceRefV1 {
                person_id: "a".repeat(64),
                device_id: "b".repeat(32),
                source_workspace_id: "host".into(),
            },
            source_ref: PdiSoftwareSourceRefV1 {
                person_id: "a".repeat(64),
                device_id: "c".repeat(32),
                source_workspace_id: "personal".into(),
                software_id: "beichen".into(),
            },
            content_version: "d".repeat(64),
            asset: PersonalAppearanceTransferAsset {
                asset_id: "e".repeat(32),
                sha256: "f".repeat(64),
                byte_length: 16,
                mime_type: "image/png".into(),
            },
        };
        task.source = binding.object().unwrap();
        let personal = CanonicalTransferPurpose::PersonalAppearance(binding);
        assert!(profile.permits_transfer_task(&task, Some(&personal), &actor, &actor));
        task.direction = TransferDirection::Upload;
        assert!(!profile.permits_transfer_task(&task, Some(&personal), &actor, &actor));
        let CanonicalTransferPurpose::PersonalAppearance(binding) = &personal else {
            unreachable!()
        };
        let personal_upload = TransferResourceRequest::PersonalAppearanceUpload {
            source_ref: binding.source_ref.clone(),
            content_version: binding.content_version.clone(),
            asset_id: binding.asset.asset_id.clone(),
            source: task.source.clone(),
        };
        assert!(!profile.permits_transfer_resource(&personal_upload));
        let appearance = TransferResourceRequest::AppearanceUpload {
            version: "d".repeat(64),
            asset_id: "e".repeat(32),
            source: task.source.clone(),
        };
        assert!(profile.permits_transfer_resource(&appearance));
        let file = TransferResourceRequest::FileUpload {
            parent_ref: "parent".into(),
            name: "file".into(),
            overwrite: None,
            source: task.source,
            total_bytes: 16,
        };
        assert!(!profile.permits_transfer_resource(&file));
        assert!(ServerContentProfile::Standard.permits_transfer_resource(&file));
    }

    #[test]
    fn mobile_content_profile_keeps_plain_presence_but_never_accepts_or_projects_pixel_positions() {
        let mut draft = Some(ServerConversationPresenceDraft {
            state: ServerConversationPresenceState::Available,
            status_text: "available".into(),
            pixel_room: None,
            ttl_ms: 30_000,
        });
        assert!(ServerContentProfile::Mobile.permits_presence(&draft));
        assert!(ServerContentProfile::Mobile.permits_presence(&None));
        draft.as_mut().unwrap().pixel_room = Some(ServerConversationPixelRoomProjection {
            x_per_mille: 500,
            y_per_mille: 500,
            activity: ServerConversationPixelRoomActivity::Status,
            furniture_id: None,
        });
        assert!(!ServerContentProfile::Mobile.permits_presence(&draft));
        assert!(ServerContentProfile::Standard.permits_presence(&draft));
        let mut presence = Some(ServerConversationPresence {
            state: draft.as_ref().unwrap().state,
            status_text: "available".into(),
            pixel_room: draft.unwrap().pixel_room,
            updated_at_unix_ms: 1,
            expires_at_unix_ms: 30_001,
        });
        let original = presence.clone();
        ServerContentProfile::Standard.project_presence(&mut presence);
        assert_eq!(presence, original);
        ServerContentProfile::Mobile.project_presence(&mut presence);
        let mut expected = original;
        expected.as_mut().unwrap().pixel_room = None;
        assert_eq!(presence, expected);
    }
}
