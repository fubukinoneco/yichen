//! Finite Host-owned recovery facts in the original task journal, never grants.
use super::*;
use yichen_contracts::{ComponentUserDataDownloadOperation, TransferDirection,
    COMPONENT_USER_DATA_TRANSFER_DOMAIN, COMPONENT_USER_DATA_TRANSFER_MAX_BYTES,
    validate_component_user_data_transfer_path};

pub const CANONICAL_TRANSFER_PURPOSE_MAX_BYTES: usize = 2_048;
const PERSONAL_APPEARANCE_PURPOSE_MAX_BYTES: usize = 4_096;
const CONVERSATION_MEDIA_PURPOSE_MAX_BYTES: usize = 8_192;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentAssetBinding {
    pub contract_version: u16,
    pub host_owner_person_id: String,
    pub host_personal_workspace_id: String,
    pub component_id: String,
    pub originating_instance_id: String,
    pub asset_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentUserDataBinding {
    pub contract_version: u16,
    pub host_owner_person_id: String,
    pub host_personal_workspace_id: String,
    pub member_id: String,
    pub component_id: String,
    pub originating_instance_id: String,
    pub relative_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "binding", rename_all = "snake_case", deny_unknown_fields)]
pub enum CanonicalTransferPurpose {
    ConversationMedia(yichen_contracts::ConversationMediaTransferBindingV1),
    PersonalAppearance(yichen_contracts::PersonalAppearanceTransferBinding),
    ComponentAssetUpload(ComponentAssetBinding),
    ComponentUserDataDownload {
        binding: ComponentUserDataBinding,
        operation: ComponentUserDataDownloadOperation,
    },
    ComponentUserDataAtomicReplaceUpload(ComponentUserDataBinding),
}

impl ComponentUserDataBinding {
    fn validate(&self, allow_empty_path: bool) -> Result<(), CoreError> {
        if self.contract_version != 1 { return Err(CoreError::InvalidContract); }
        for value in [&self.host_owner_person_id, &self.host_personal_workspace_id, &self.member_id,
            &self.component_id, &self.originating_instance_id] {
            validate_id(value)?;
            if value.bytes().any(|byte| byte.is_ascii_control()) {
                return Err(CoreError::InvalidContract);
            }
        }
        if self.component_id.split('.').count() < 2 || self.component_id.split('.').any(|part|
            part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_lowercase()
                || byte.is_ascii_digit() || byte == b'_')) {
            return Err(CoreError::InvalidContract);
        }
        validate_component_user_data_transfer_path(&self.relative_path, allow_empty_path)
            .map_err(|_| CoreError::InvalidContract)
    }
}

impl ComponentAssetBinding {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.contract_version != 1 { return Err(CoreError::InvalidContract); }
        for value in [&self.host_owner_person_id, &self.host_personal_workspace_id,
            &self.component_id, &self.originating_instance_id, &self.asset_id] {
            validate_id(value)?;
            if value.bytes().any(|byte| byte.is_ascii_control()) {
                return Err(CoreError::InvalidContract);
            }
        }
        if self.component_id.split('.').count() < 2 || self.component_id.split('.').any(|part|
            part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_lowercase()
                || byte.is_ascii_digit() || byte == b'_')) {
            return Err(CoreError::InvalidContract);
        }
        Ok(())
    }
}

impl CanonicalTransferPurpose {
    pub fn validate_actor(&self, actor: &TransferActor) -> Result<(), CoreError> {
        actor.validate().map_err(|_| CoreError::InvalidContract)?;
        match self {
            Self::ConversationMedia(binding) => {
                binding.validate().map_err(|_| CoreError::InvalidContract)?;
                let local_reply = matches!(binding, yichen_contracts::ConversationMediaTransferBindingV1::Upload {binding}
                    if matches!(binding.publication,yichen_contracts::ConversationMediaPublicationV1::NativeReply {..}));
                if !matches!(actor, TransferActor::TrustedDevice { .. } | TransferActor::ServerMember { .. })
                    && !(local_reply && matches!(actor,TransferActor::LocalCaller {..})) {
                    return Err(CoreError::Conflict);
                }
            }
            Self::PersonalAppearance(binding) => {
                binding.validate().map_err(|_| CoreError::InvalidContract)?;
                if !matches!(actor, TransferActor::ServerMember {..})&&!matches!(actor, TransferActor::TrustedDevice { owner_id, .. }
                    if owner_id == &binding.host_source_ref.person_id) { return Err(CoreError::Conflict); }
            }
            Self::ComponentAssetUpload(binding) => {
                binding.validate()?;
                if !matches!(actor, TransferActor::ServerMember { .. }) {
                    return Err(CoreError::Conflict);
                }
            }
            Self::ComponentUserDataDownload { binding, operation } => {
                binding.validate(*operation == ComponentUserDataDownloadOperation::List)?;
                if !matches!(actor, TransferActor::ServerMember { member_id, .. }
                    if member_id == &binding.member_id) { return Err(CoreError::Conflict); }
            }
            Self::ComponentUserDataAtomicReplaceUpload(binding) => {
                binding.validate(false)?;
                if !matches!(actor, TransferActor::ServerMember { member_id, .. }
                    if member_id == &binding.member_id) { return Err(CoreError::Conflict); }
            }
        }
        if serde_json::to_vec(self).map_err(|_| CoreError::InvalidContract)?.len()
            > self.byte_limit() {
            return Err(CoreError::LimitExceeded);
        }
        Ok(())
    }

    pub fn validate_task(&self, descriptor: &UnifiedTransferDescriptor,
        actor: &TransferActor) -> Result<(), CoreError> {
        self.validate_actor(actor)?;
        descriptor.validate().map_err(|_| CoreError::InvalidContract)?;
        match self {
            Self::ConversationMedia(binding) => binding.validate_task(descriptor, actor)
                .map_err(|_| CoreError::Conflict)?,
            Self::PersonalAppearance(binding) => binding.validate_task(descriptor, actor)
                .map_err(|_| CoreError::Conflict)?,
            Self::ComponentAssetUpload(_) => {
                if descriptor.direction != TransferDirection::Upload
                    || descriptor.sink.domain != "component.file_asset" {
                    return Err(CoreError::Conflict);
                }
            }
            Self::ComponentUserDataDownload { operation, .. } => {
                if descriptor.direction != TransferDirection::Download
                    || descriptor.source.domain != COMPONENT_USER_DATA_TRANSFER_DOMAIN
                    || descriptor.sink.domain != "system.local_file_manager"
                    || descriptor.total_bytes > operation.max_bytes()
                    || descriptor.expected_sha256.as_ref() != Some(&descriptor.source.version) {
                    return Err(CoreError::Conflict);
                }
            }
            Self::ComponentUserDataAtomicReplaceUpload(_) => {
                if descriptor.direction != TransferDirection::Upload
                    || descriptor.source.domain != COMPONENT_USER_DATA_TRANSFER_DOMAIN
                    || descriptor.sink.domain != COMPONENT_USER_DATA_TRANSFER_DOMAIN
                    || descriptor.total_bytes > COMPONENT_USER_DATA_TRANSFER_MAX_BYTES
                    || descriptor.expected_sha256.as_ref() != Some(&descriptor.source.version) {
                    return Err(CoreError::Conflict);
                }
            }
        }
        Ok(())
    }

    fn byte_limit(&self) -> usize {
        match self { Self::PersonalAppearance(_) => PERSONAL_APPEARANCE_PURPOSE_MAX_BYTES,
            Self::ConversationMedia(_) => CONVERSATION_MEDIA_PURPOSE_MAX_BYTES,
            _ => CANONICAL_TRANSFER_PURPOSE_MAX_BYTES }
    }
}

pub(super) fn decode(value: serde_json::Value) -> Result<CanonicalTransferPurpose, CoreError> {
    if serde_json::to_vec(&value).map_err(|_| CoreError::InvalidContract)?.len()
        > CONVERSATION_MEDIA_PURPOSE_MAX_BYTES {
        return Err(CoreError::LimitExceeded);
    }
    let purpose: CanonicalTransferPurpose = serde_json::from_value(value).map_err(|_| CoreError::InvalidContract)?;
    if serde_json::to_vec(&purpose).map_err(|_| CoreError::InvalidContract)?.len() > purpose.byte_limit() {
        return Err(CoreError::LimitExceeded);
    }
    Ok(purpose)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn userdata_binding() -> ComponentUserDataBinding {
        ComponentUserDataBinding { contract_version: 1, host_owner_person_id: "host-person".into(),
            host_personal_workspace_id: "host-workspace".into(), member_id: "member".into(),
            component_id: "yichen.reader".into(), originating_instance_id: "original-instance".into(),
            relative_path: "notes.json".into() }
    }

    #[test]
    fn userdata_purpose_recovers_only_original_owner_scope_and_cannot_substitute_member() {
        let purpose = CanonicalTransferPurpose::ComponentUserDataDownload { binding: userdata_binding(),
            operation: ComponentUserDataDownloadOperation::Read };
        let actor = TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() };
        purpose.validate_actor(&actor).unwrap();
        let encoded = json(&purpose).unwrap();
        assert_eq!(decode(encoded.clone()).unwrap(), purpose);
        let text = serde_json::to_string(&encoded).unwrap();
        for forbidden in ["client_session_id", "nonce", "device_id", "request_fingerprint", "source", "sha256"] {
            assert!(!text.contains(forbidden));
        }
        assert_eq!(purpose.validate_actor(&TransferActor::ServerMember {
            member_id: "other-member".into(), device_id: "device".into(),
        }), Err(CoreError::Conflict));
        let mut untrusted = encoded;
        untrusted["binding"]["binding"]["client_session_id"] = "new-authentication".into();
        assert!(decode(untrusted).is_err());
    }

    #[test]
    fn userdata_purpose_enforces_finite_domains_direction_and_hash_without_conflating_host_workspaces() {
        let actor = TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() };
        let purpose = CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(userdata_binding());
        let mut descriptor = UnifiedTransferDescriptor {
            identity: yichen_contracts::UnifiedTransferIdentity { protocol_version: 1, source_id: "published-server-workspace".into(),
                transfer_id: "original-task".into(), idempotency_key: "original-op".into() },
            direction: TransferDirection::Upload,
            source: yichen_contracts::TransferObjectRef { domain: COMPONENT_USER_DATA_TRANSFER_DOMAIN.into(),
                object_id: "owned-byte-stage".into(), version: "a".repeat(64), binding_generation: 8 },
            sink: yichen_contracts::TransferObjectRef { domain: COMPONENT_USER_DATA_TRANSFER_DOMAIN.into(),
                object_id: "original-native-stage".into(), version: "staging".into(), binding_generation: 6 },
            total_bytes: COMPONENT_USER_DATA_TRANSFER_MAX_BYTES, chunk_bytes: 32768,
            checksum_algorithm: yichen_contracts::TransferChecksumAlgorithm::Sha256, expected_sha256: Some("a".repeat(64)),
        };
        purpose.validate_task(&descriptor, &actor).unwrap();
        descriptor.total_bytes += 1;
        assert_eq!(purpose.validate_task(&descriptor, &actor), Err(CoreError::Conflict));
        descriptor.total_bytes = 0;
        purpose.validate_task(&descriptor, &actor).unwrap();
        assert_ne!(descriptor.identity.source_id, userdata_binding().host_personal_workspace_id);
        descriptor.sink.domain = "component.file_asset".into();
        assert_eq!(purpose.validate_task(&descriptor, &actor), Err(CoreError::Conflict));
        descriptor.sink.domain = "system.local_file_manager".into();
        descriptor.direction = TransferDirection::Download;
        let list = CanonicalTransferPurpose::ComponentUserDataDownload { binding: userdata_binding(),
            operation: ComponentUserDataDownloadOperation::List };
        descriptor.total_bytes = ComponentUserDataDownloadOperation::List.max_bytes();
        list.validate_task(&descriptor, &actor).unwrap();
        descriptor.expected_sha256 = None;
        assert_eq!(list.validate_task(&descriptor, &actor), Err(CoreError::Conflict));
    }

    #[test]
    fn canonical_component_purpose_keeps_only_original_recovery_facts_and_never_authorizes_an_actor() {
        let purpose = CanonicalTransferPurpose::ComponentAssetUpload(ComponentAssetBinding {
            contract_version: 1, host_owner_person_id: "host-person".into(),
            host_personal_workspace_id: "host-workspace".into(),
            component_id: "yichen.reader".into(), originating_instance_id: "original-instance".into(),
            asset_id: "original-asset".into(),
        });
        let actor = TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() };
        assert_eq!(purpose.validate_actor(&actor), Ok(()));
        let value = json(&purpose).unwrap();
        assert_eq!(decode(value.clone()).unwrap(), purpose);
        for field in ["nonce", "session", "path", "headers", "member_id", "device_id"] {
            assert!(value["binding"].get(field).is_none());
        }
        let mut untrusted = value;
        untrusted["binding"]["path"] = "C:/arbitrary".into();
        assert!(decode(untrusted).is_err());
        assert_eq!(purpose.validate_actor(&TransferActor::LocalCaller {
            caller_id: "owner".into(), device_id: "device".into(),
        }), Err(CoreError::Conflict));
    }

    #[test]
    fn personal_appearance_purpose_bounds_actual_escaped_sources_without_expanding_old_kinds() {
        use yichen_contracts::{PdiHostSourceRefV1,PdiSoftwareSourceRefV1,PersonalAppearanceTransferAsset,PersonalAppearanceTransferBinding};
        let mut binding=PersonalAppearanceTransferBinding {host_source_ref:PdiHostSourceRefV1 {person_id:"a".repeat(64),
            device_id:"b".repeat(32),source_workspace_id:"x".into()},source_ref:PdiSoftwareSourceRefV1 {person_id:"a".repeat(64),
            device_id:"c".repeat(32),source_workspace_id:"y".into(),software_id:"beichen".into()},content_version:"d".repeat(64),
            asset:PersonalAppearanceTransferAsset {asset_id:"e".repeat(32),sha256:"f".repeat(64),byte_length:1_400_000,mime_type:"image/png".into()}};
        let baseline=serde_json::to_vec(&CanonicalTransferPurpose::PersonalAppearance(binding.clone())).unwrap().len();
        // Original source_workspace validates UTF-8 bytes <=512 and rejects
        // whitespace/control. Only quote/backslash can expand, at most 2x.
        for workspace in ["\\".repeat(512),"\"".repeat(512),"\u{1f642}".repeat(128)] {
            binding.host_source_ref.source_workspace_id=workspace.clone();
            binding.source_ref.source_workspace_id=workspace;
            binding.validate().unwrap();
            let purpose=CanonicalTransferPurpose::PersonalAppearance(binding.clone());
            let bytes=serde_json::to_vec(&purpose).unwrap();
            assert!(bytes.len()<=baseline+2*(512*2-1));
            assert!(bytes.len()<PERSONAL_APPEARANCE_PURPOSE_MAX_BYTES);
            assert_eq!(decode(serde_json::to_value(&purpose).unwrap()).unwrap(),purpose);
            purpose.validate_actor(&TransferActor::TrustedDevice {owner_id:"a".repeat(64),device_id:"c".repeat(32)}).unwrap();
        }
        for workspace in ["\u{0}".repeat(512),"\n".repeat(512),"x".repeat(513)] {
            binding.source_ref.source_workspace_id=workspace;
            assert!(binding.validate().is_err());
        }
        let mut old=userdata_binding();old.relative_path="x".repeat(2100);
        let old=CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(old);
        assert_eq!(old.byte_limit(),2_048);
        assert_eq!(decode(serde_json::to_value(old).unwrap()),Err(CoreError::LimitExceeded));
    }
}
